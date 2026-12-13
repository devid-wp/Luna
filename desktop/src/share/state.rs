//! Явна модель станів демонстрації. Усі переходи йдуть через [`ShareMachine`];
//! недозволений перехід повертає помилку й не змінює стан.

use super::error::ShareError;

#[derive(Debug, Clone, PartialEq)]
pub enum ShareState {
    /// Демонстрація не запущена.
    Idle,
    /// Користувач обирає тип джерела й налаштування звуку.
    SelectingSource,
    /// Іде системний вибір джерела й запуск захоплення.
    Preparing,
    /// Джерело вибране й віддало кадри; очікуємо підтвердження початку.
    Preview,
    /// Демонстрація активна.
    Live,
    /// Призупинено (лише якщо backend це підтримує).
    Paused,
    /// Завершення: сесію захоплення закривають.
    Stopping,
    /// Помилка; сесії захоплення вже немає.
    Error(ShareError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidTransition {
    pub from: &'static str,
    pub action: &'static str,
}

impl ShareState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::SelectingSource => "SelectingSource",
            Self::Preparing => "Preparing",
            Self::Preview => "Preview",
            Self::Live => "Live",
            Self::Paused => "Paused",
            Self::Stopping => "Stopping",
            Self::Error(_) => "Error",
        }
    }

    #[cfg(test)]
    /// Чи може існувати відкрита сесія захоплення (або запуск, що триває).
    /// Саме за цим ознакою заборонено другий запуск.
    pub fn holds_capture(&self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Preview | Self::Live | Self::Paused | Self::Stopping
        )
    }
}

#[derive(Debug)]
pub struct ShareMachine {
    state: ShareState,
    /// Чи підтримує backend паузу. Зараз `luna-capture-api` паузи не має.
    pause_supported: bool,
}

type Step = Result<(), InvalidTransition>;

impl ShareMachine {
    pub fn new(pause_supported: bool) -> Self {
        Self {
            state: ShareState::Idle,
            pause_supported,
        }
    }

    pub fn state(&self) -> &ShareState {
        &self.state
    }

    pub fn pause_supported(&self) -> bool {
        self.pause_supported
    }

    fn go(&mut self, ok: bool, action: &'static str, to: ShareState) -> Step {
        if ok {
            self.state = to;
            Ok(())
        } else {
            Err(InvalidTransition {
                from: self.state.name(),
                action,
            })
        }
    }

    /// Idle → SelectingSource.
    pub fn open(&mut self) -> Step {
        self.go(
            matches!(self.state, ShareState::Idle),
            "open",
            ShareState::SelectingSource,
        )
    }

    /// SelectingSource → Idle (користувач передумав) або Error → Idle.
    pub fn close(&mut self) -> Step {
        let ok = matches!(
            self.state,
            ShareState::SelectingSource | ShareState::Error(_)
        );
        self.go(ok, "close", ShareState::Idle)
    }

    /// Error → SelectingSource.
    pub fn retry(&mut self) -> Step {
        self.go(
            matches!(self.state, ShareState::Error(_)),
            "retry",
            ShareState::SelectingSource,
        )
    }

    /// SelectingSource → Preparing.
    pub fn prepare(&mut self) -> Step {
        self.go(
            matches!(self.state, ShareState::SelectingSource),
            "prepare",
            ShareState::Preparing,
        )
    }

    /// Preparing → Preview.
    pub fn ready(&mut self) -> Step {
        self.go(
            matches!(self.state, ShareState::Preparing),
            "ready",
            ShareState::Preview,
        )
    }

    /// Preview → Live.
    pub fn go_live(&mut self) -> Step {
        self.go(
            matches!(self.state, ShareState::Preview),
            "go_live",
            ShareState::Live,
        )
    }

    /// Live → Paused (лише якщо підтримується).
    pub fn pause(&mut self) -> Step {
        let ok = self.pause_supported && matches!(self.state, ShareState::Live);
        self.go(ok, "pause", ShareState::Paused)
    }

    /// Paused → Live.
    pub fn resume(&mut self) -> Step {
        self.go(
            matches!(self.state, ShareState::Paused),
            "resume",
            ShareState::Live,
        )
    }

    /// Preparing | Preview | Live | Paused → Stopping.
    pub fn begin_stop(&mut self) -> Step {
        let ok = matches!(
            self.state,
            ShareState::Preparing | ShareState::Preview | ShareState::Live | ShareState::Paused
        );
        self.go(ok, "begin_stop", ShareState::Stopping)
    }

    /// Stopping → Idle, або Stopping → Error, якщо зупинка була наслідком помилки.
    pub fn finish_stop(&mut self, error: Option<ShareError>) -> Step {
        let to = error.map_or(ShareState::Idle, ShareState::Error);
        self.go(
            matches!(self.state, ShareState::Stopping),
            "finish_stop",
            to,
        )
    }

    /// Preparing → Error, коли сесії захоплення ще не існує (backend не запустився).
    pub fn fail_before_start(&mut self, error: ShareError) -> Step {
        self.go(
            matches!(self.state, ShareState::Preparing),
            "fail_before_start",
            ShareState::Error(error),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err() -> ShareError {
        ShareError::capture_failed()
    }

    #[test]
    fn happy_path() {
        let mut m = ShareMachine::new(false);
        m.open().unwrap();
        m.prepare().unwrap();
        m.ready().unwrap();
        m.go_live().unwrap();
        m.begin_stop().unwrap();
        m.finish_stop(None).unwrap();
        assert_eq!(*m.state(), ShareState::Idle);
    }

    #[test]
    fn second_start_is_rejected_while_capture_is_held() {
        for setup in [
            |m: &mut ShareMachine| {
                m.open().unwrap();
                m.prepare().unwrap();
            },
            |m: &mut ShareMachine| {
                m.open().unwrap();
                m.prepare().unwrap();
                m.ready().unwrap();
            },
            |m: &mut ShareMachine| {
                m.open().unwrap();
                m.prepare().unwrap();
                m.ready().unwrap();
                m.go_live().unwrap();
            },
            |m: &mut ShareMachine| {
                m.open().unwrap();
                m.prepare().unwrap();
                m.begin_stop().unwrap();
            },
        ] {
            let mut m = ShareMachine::new(true);
            setup(&mut m);
            assert!(m.state().holds_capture());
            let before = m.state().clone();
            assert!(m.open().is_err());
            assert!(m.prepare().is_err());
            assert!(m.retry().is_err());
            assert_eq!(*m.state(), before, "стан не змінюється при відмові");
        }
    }

    #[test]
    fn pause_requires_backend_support() {
        let mut m = ShareMachine::new(false);
        m.open().unwrap();
        m.prepare().unwrap();
        m.ready().unwrap();
        m.go_live().unwrap();
        assert!(m.pause().is_err());
        assert_eq!(*m.state(), ShareState::Live);

        let mut m = ShareMachine::new(true);
        m.open().unwrap();
        m.prepare().unwrap();
        m.ready().unwrap();
        m.go_live().unwrap();
        m.pause().unwrap();
        assert!(m.pause().is_err());
        m.resume().unwrap();
        assert_eq!(*m.state(), ShareState::Live);
    }

    #[test]
    fn error_paths() {
        let mut m = ShareMachine::new(false);
        m.open().unwrap();
        m.prepare().unwrap();
        m.fail_before_start(err()).unwrap();
        assert!(!m.state().holds_capture());
        m.retry().unwrap();
        m.close().unwrap();
        assert_eq!(*m.state(), ShareState::Idle);

        // Помилка під час активної демонстрації проходить через Stopping.
        m.open().unwrap();
        m.prepare().unwrap();
        m.ready().unwrap();
        m.go_live().unwrap();
        assert!(m.fail_before_start(err()).is_err());
        m.begin_stop().unwrap();
        m.finish_stop(Some(err())).unwrap();
        assert!(matches!(m.state(), ShareState::Error(_)));
    }

    #[test]
    fn cannot_skip_steps() {
        let mut m = ShareMachine::new(true);
        assert!(m.prepare().is_err());
        assert!(m.ready().is_err());
        assert!(m.go_live().is_err());
        assert!(m.begin_stop().is_err());
        assert!(m.finish_stop(None).is_err());
        m.open().unwrap();
        assert!(m.go_live().is_err());
        assert!(m.open().is_err());
    }
}
