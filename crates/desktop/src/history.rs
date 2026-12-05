use crate::{catalog, comparison::ActionSample, priority};
use eframe::egui;
use std::time::{SystemTime, UNIX_EPOCH};

const FILE: &str = "action-history.json";
const WEEK: u64 = 7 * 24 * 3600;
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub struct History {
    items: Vec<(u64, ActionSample)>,
    previous: Option<ActionSample>,
    error: Option<String>,
}
impl History {
    pub fn open() -> Self {
        let loaded = catalog::data_dir().and_then(|d| priority::load(&d.join(FILE)));
        let mut history = Self {
            items: Vec::new(),
            previous: None,
            error: None,
        };
        match loaded {
            Ok(items) => history.items = items,
            Err(e) => history.error = Some(e.to_string()),
        }
        let before = history.items.len();
        history
            .items
            .retain(|(t, _)| now().saturating_sub(*t) < WEEK);
        if history.items.len() != before {
            history.save();
        }
        history
    }
    fn save(&mut self) {
        self.error = catalog::data_dir()
            .and_then(|d| priority::store(&d, FILE, &self.items))
            .err()
            .map(|e| e.to_string());
    }
    pub fn observe(&mut self, mut sample: ActionSample) {
        sample.qpc = None;
        if self.previous.as_ref() == Some(&sample) {
            return;
        }
        let first = self.previous.is_none();
        self.previous = Some(sample.clone());
        if first && sample == ActionSample::default() {
            return;
        }
        let t = now();
        self.items
            .retain(|(time, _)| t.saturating_sub(*time) < WEEK);
        if self.items.len() >= 256 {
            self.items.remove(0);
        }
        self.items.push((t, sample));
        self.save();
    }
    pub fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.error {
            ui.label(e);
        }
        if ui.button("Очистить историю действий").clicked() {
            self.items.clear();
            self.save();
        }
        for (t, s) in self.items.iter().rev() {
            let mut active = Vec::new();
            for (applied, name) in [
                (s.awake, "экран"),
                (s.priority, "приоритет игры"),
                (s.unrestricted_speed, "скорость процесса"),
                (s.power, "питание"),
                (s.cpu_sets, "ядра"),
                (s.pointer, "указатель"),
                (s.laptop_performance, "питание ноутбука"),
                (s.search_paused, "пауза поиска"),
                (s.trim_completed, "очистка RAM"),
            ] {
                if applied {
                    active.push(name.to_owned());
                }
            }
            if s.lowered > 0 {
                active.push(format!("замедлено процессов: {}", s.lowered));
            }
            if s.closed > 0 {
                active.push(format!("закрыто программ: {}", s.closed));
            }
            if active.is_empty() {
                active.push("Нет подтверждённых действий".into());
            }
            ui.label(format!(
                "{} мин назад · {}",
                now().saturating_sub(*t) / 60,
                active.join(", ")
            ));
        }
    }
}
