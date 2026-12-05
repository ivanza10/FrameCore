//! Statistics for a single PresentMon v1 presentation stream.
use std::{collections::BTreeMap, io::Read};

#[derive(Debug)]
pub struct Capture {
    pub frames_ms: Vec<f64>,
    pub swap_chains: usize,
    pub average_fps: f64,
    pub low_1_fps: Option<f64>,
    pub low_01_fps: Option<f64>,
    pub p99_ms: f64,
    pub severe_per_minute: f64,
    pub quality_warning: Option<String>,
    pub slow_frames: usize,
    pub slow_frames_ms: f64,
}

impl Capture {
    pub fn duration_seconds(&self) -> f64 {
        self.frames_ms.iter().sum::<f64>() / 1000.0
    }

    pub fn validate_run(&self, seconds: u64) -> Result<(), String> {
        if let Some(warning) = &self.quality_warning {
            return Err(warning.clone());
        }
        if (self.duration_seconds() - seconds as f64).abs() > 5. || self.low_1_fps.is_none() {
            return Err("Недостаточная длительность или число кадров для сравнения.".into());
        }
        Ok(())
    }

    pub fn slow_frames_per_minute(&self) -> f64 {
        60.0 * self.slow_frames as f64 / self.duration_seconds()
    }
}

pub fn read_capture(input: impl Read, pid: u32) -> Result<Capture, String> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(input);
    let headers = reader.byte_headers().map_err(|err| err.to_string())?;
    let column = |name: &[u8]| {
        headers
            .iter()
            .position(|header| header.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("В CSV нет столбца {}", String::from_utf8_lossy(name)))
    };
    let (pid_col, chain_col, time_col) = (
        column(b"ProcessID")?,
        column(b"SwapChainAddress")?,
        column(b"msBetweenPresents")?,
    );

    let stamp = headers.iter().position(|name| {
        name.eq_ignore_ascii_case(b"QPCTime") || name.eq_ignore_ascii_case(b"TimeInSeconds")
    });
    let mut last_time = BTreeMap::<Vec<u8>, f64>::new();
    let mut invalid = std::collections::BTreeSet::new();
    let mut chains = BTreeMap::<Vec<u8>, Vec<f64>>::new();
    for row in reader.byte_records() {
        let row = row.map_err(|err| err.to_string())?;
        let row_pid = std::str::from_utf8(&row[pid_col])
            .ok()
            .and_then(|value| value.parse::<u32>().ok());
        if row_pid != Some(pid) || row[chain_col].is_empty() {
            continue;
        }
        if let Some(i) = stamp {
            let time = String::from_utf8_lossy(&row[i])
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite());
            if !time.is_some_and(|v| {
                last_time
                    .insert(row[chain_col].to_vec(), v)
                    .is_none_or(|last| last < v)
            }) {
                invalid.insert(row[chain_col].to_vec());
            }
        }
        let Ok(ms) = String::from_utf8_lossy(&row[time_col]).parse::<f64>() else {
            invalid.insert(row[chain_col].to_vec());
            continue;
        };
        if ms.is_finite() && ms > 0.0 {
            chains.entry(row[chain_col].to_vec()).or_default().push(ms);
        } else if ms != 0.0 {
            invalid.insert(row[chain_col].to_vec());
        }
    }
    let swap_chains = chains.len();
    let mut streams: Vec<_> = chains.into_iter().collect();
    streams.sort_by_key(|(_, frames)| frames.len());
    let (id, frames_ms) = streams
        .pop()
        .filter(|(_, frames)| frames.len() >= 2)
        .ok_or("Недостаточно кадров выбранного процесса. Запустите запись во время игры.")?;
    let total: f64 = frames_ms.iter().sum();
    let mut ordered = frames_ms.clone();
    ordered.sort_unstable_by(|left, right| right.total_cmp(left));
    let low_fps = |divisor: usize| {
        (ordered.len() >= divisor).then(|| {
            let count = ordered.len().div_ceil(divisor);
            1000.0 * count as f64 / ordered[..count].iter().sum::<f64>()
        })
    };
    let slow = ordered.iter().take_while(|&&ms| ms >= 50.0);
    Ok(Capture {
        p99_ms: ordered[ordered.len() / 100],
        severe_per_minute: 60_000.0 * ordered.iter().take_while(|&&ms| ms >= 100.0).count() as f64
            / total,
        quality_warning: if invalid.contains(&id) {
            Some("Повреждены интервалы или порядок временных меток.".into())
        } else if streams
            .last()
            .is_some_and(|(_, other)| other.len() * 10 >= frames_ms.len() * 9)
        {
            Some("Две сопоставимые цепочки кадров. Основная цепочка неоднозначна.".into())
        } else {
            None
        },
        average_fps: 1000.0 * frames_ms.len() as f64 / total,
        low_1_fps: low_fps(100),
        low_01_fps: low_fps(1000),
        slow_frames: slow.clone().count(),
        slow_frames_ms: slow.sum(),
        frames_ms,
        swap_chains,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn isolates_pid_and_dominant_swap_chain() {
        let mut csv = String::from("Application,ProcessID,SwapChainAddress,msBetweenPresents\n");
        for _ in 0..99 {
            writeln!(csv, "\"Game, exe\",8,main,10").unwrap();
        }
        csv.push_str("Game,8,main,100\nGame,8,main,NaN\nGame,8,overlay,200\nOther,9,main,500\n");
        let result = read_capture(csv.as_bytes(), 8).unwrap();
        assert_eq!(result.frames_ms.len(), 100);
        assert_eq!(result.frames_ms[99], 100.0);
        assert_eq!(result.swap_chains, 2);
        assert_eq!(result.low_1_fps, Some(10.0));
        assert_eq!(result.low_01_fps, None);
        assert_eq!(result.slow_frames, 1);
        assert!((result.average_fps - 100_000.0 / 1090.0).abs() < 1e-10);
    }

    #[test]
    fn normalizes_slow_frames_by_the_recorded_duration() {
        let input = "ProcessID,SwapChainAddress,msBetweenPresents\n8,main,950\n8,main,50\n";
        let result = read_capture(input.as_bytes(), 8).unwrap();
        assert_eq!(result.duration_seconds(), 1.0);
        assert!(result.validate_run(60).is_err());
        assert_eq!(result.slow_frames_per_minute(), 120.0);
    }

    #[test]
    fn capture_with_qpc_timestamps_preserves_fps_metrics() {
        let input = "\u{feff}Application,ProcessID,SwapChainAddress,msBetweenPresents,QPCTime\nGame.exe,8,main,15,912300001\nGame.exe,8,main,25,912550001\n";
        let result = read_capture(input.as_bytes(), 8).unwrap();
        assert_eq!(result.frames_ms, [15.0, 25.0]);
        assert_eq!(result.average_fps, 50.0);
    }

    #[test]
    fn distinguishes_bad_schema_from_empty_capture() {
        assert!(
            read_capture("PID,Time\n".as_bytes(), 1)
                .unwrap_err()
                .contains("ProcessID")
        );
        assert!(
            read_capture(
                "ProcessID,SwapChainAddress,msBetweenPresents\n".as_bytes(),
                1
            )
            .unwrap_err()
            .contains("Недостаточно")
        );
    }
}

#[cfg(test)]
mod quality_tests {
    use super::*;
    #[test]
    fn backward_clock_and_ambiguous_chain_are_flagged() {
        for input in [
            "1,a,12,99\n1,a,13,98\n",
            "1,a,12,1\n1,b,12,2\n1,b,12,3\n1,a,12,4\n",
        ] {
            let csv = format!("ProcessID,SwapChainAddress,msBetweenPresents,QPCTime\n{input}");
            assert!(
                read_capture(csv.as_bytes(), 1)
                    .unwrap()
                    .quality_warning
                    .is_some()
            );
        }
    }
}
