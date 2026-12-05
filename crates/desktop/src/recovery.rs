use std::io;
use std::time::Instant;

#[derive(Default)]
pub struct Errors(Vec<String>);
impl Errors {
    pub fn attempt(&mut self, label: &str, action: impl FnOnce() -> io::Result<()>) {
        if let Err(error) = action() {
            self.0.push(format!("{label}: {error}"));
        }
    }
    pub fn finish(self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(self.0.join("\n")))
        }
    }
}

#[derive(Clone, Copy)]
pub enum Run {
    Automatic,
    Manual {
        until: Instant,
        following_games: bool,
    },
}

impl Run {
    pub fn resume_manual(self, now: Instant, game_running: bool) -> Option<Self> {
        match self {
            Self::Manual {
                until,
                following_games,
            } if until > now && (!following_games || game_running) => Some(self),
            _ => None,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_comparison_resumes_only_valid_manual_session() {
        let now = Instant::now();
        let original = Run::Manual {
            until: now + std::time::Duration::from_secs(30),
            following_games: true,
        };
        assert!(original.resume_manual(now, true).is_some());
        assert!(original.resume_manual(now, false).is_none());
        assert!(
            original
                .resume_manual(now + std::time::Duration::from_secs(31), true)
                .is_none()
        );
        assert!(Run::Automatic.resume_manual(now, true).is_none());
    }
    #[test]
    fn successful_restores_finish_after_an_independent_failure() {
        let mut pending = [true, true];
        let mut errors = Errors::default();
        errors.attempt("priority", || Err(io::Error::other("denied")));
        errors.attempt("power", || {
            pending[1] = false;
            Ok(())
        });
        assert!(errors.finish().is_err());
        assert_eq!(pending, [true, false]);
    }
}
