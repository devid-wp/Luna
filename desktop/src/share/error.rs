//! Помилки демонстрації для користувача. Тексти українською; технічні
//! подробиці backend'а (вони не локалізовані) йдуть лише в лог.

use luna_capture_api::CaptureError;

use crate::texts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Cancelled,
    SourceUnavailable,
    PermissionDenied,
    AudioUnavailable,
    SourceLost,
    CaptureFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareError {
    pub kind: ErrorKind,
}

impl ShareError {
    pub fn new(kind: ErrorKind) -> Self {
        Self { kind }
    }

    #[cfg(test)]
    pub fn capture_failed() -> Self {
        Self::new(ErrorKind::CaptureFailed)
    }

    pub fn title(&self) -> &'static str {
        match self.kind {
            ErrorKind::Cancelled => texts::ERR_CANCELLED_TITLE,
            ErrorKind::SourceUnavailable => texts::ERR_SOURCE_UNAVAILABLE_TITLE,
            ErrorKind::PermissionDenied => texts::ERR_PERMISSION_TITLE,
            ErrorKind::AudioUnavailable => texts::ERR_AUDIO_TITLE,
            ErrorKind::SourceLost => texts::ERR_SOURCE_LOST_TITLE,
            ErrorKind::CaptureFailed => texts::ERR_CAPTURE_TITLE,
        }
    }

    pub fn text(&self) -> &'static str {
        match self.kind {
            ErrorKind::Cancelled => texts::ERR_CANCELLED_TEXT,
            ErrorKind::SourceUnavailable => texts::ERR_SOURCE_UNAVAILABLE_TEXT,
            ErrorKind::PermissionDenied => texts::ERR_PERMISSION_TEXT,
            ErrorKind::AudioUnavailable => texts::ERR_AUDIO_TEXT,
            ErrorKind::SourceLost => texts::ERR_SOURCE_LOST_TEXT,
            ErrorKind::CaptureFailed => texts::ERR_CAPTURE_TEXT,
        }
    }
}

impl From<&CaptureError> for ShareError {
    fn from(error: &CaptureError) -> Self {
        let kind = match error {
            CaptureError::Cancelled => ErrorKind::Cancelled,
            CaptureError::PermissionDenied(_) => ErrorKind::PermissionDenied,
            CaptureError::NoAudioSink | CaptureError::AudioSourceMismatch(_) => {
                ErrorKind::AudioUnavailable
            }
            CaptureError::Unsupported(_) | CaptureError::ServiceUnavailable(_) => {
                ErrorKind::SourceUnavailable
            }
            _ => ErrorKind::CaptureFailed,
        };
        Self::new(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_capture_errors() {
        let k = |e: CaptureError| ShareError::from(&e).kind;
        assert_eq!(k(CaptureError::Cancelled), ErrorKind::Cancelled);
        assert_eq!(
            k(CaptureError::PermissionDenied("x".into())),
            ErrorKind::PermissionDenied
        );
        assert_eq!(k(CaptureError::NoAudioSink), ErrorKind::AudioUnavailable);
        assert_eq!(
            k(CaptureError::AudioSourceMismatch("x".into())),
            ErrorKind::AudioUnavailable
        );
        assert_eq!(
            k(CaptureError::ServiceUnavailable("x".into())),
            ErrorKind::SourceUnavailable
        );
        assert_eq!(
            k(CaptureError::Backend("x".into())),
            ErrorKind::CaptureFailed
        );
    }
}
