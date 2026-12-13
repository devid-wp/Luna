//! XDG Desktop Portal ScreenCast. Не зависит от композитора: выбор
//! монитора/окна делает системный диалог портала.
//!
//! Сессия портала живёт в отдельном потоке со своим tokio-рантаймом и
//! закрывается при `stop()` (если её уронить — композитор прекратит шаринг).

use std::os::fd::OwnedFd;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode as PCursor, Screencast, SelectSourcesOptions, SourceType},
};
use luna_capture_api::{CaptureError, CursorMode, Result, SourceKind, VideoRequest};
use tokio::sync::oneshot;

pub(crate) struct Negotiated {
    pub fd: OwnedFd,
    pub node_id: u32,
    pub size: Option<(u32, u32)>,
    pub kind: SourceKind,
    pub restore_token: Option<String>,
}

pub(crate) struct PortalKeeper {
    close: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl PortalKeeper {
    pub fn close(&mut self) {
        if let Some(c) = self.close.take() {
            let _ = c.send(());
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for PortalKeeper {
    fn drop(&mut self) {
        self.close();
    }
}

fn map_err(e: ashpd::Error) -> CaptureError {
    use ashpd::Error as E;
    match e {
        E::Response(ashpd::desktop::ResponseError::Cancelled) => CaptureError::Cancelled,
        E::PortalNotFound(i) => CaptureError::ServiceUnavailable(format!(
            "xdg-desktop-portal не предоставляет {i}; нужен портал-бэкенд с ScreenCast"
        )),
        E::Zbus(z) => CaptureError::ServiceUnavailable(format!("D-Bus: {z}")),
        other => CaptureError::Backend(format!("портал: {other}")),
    }
}

/// Блокируется на диалоге выбора источника (до `wait`).
pub(crate) fn negotiate(req: &VideoRequest, wait: Duration) -> Result<(PortalKeeper, Negotiated)> {
    let req = req.clone();
    let (res_tx, res_rx) = mpsc::channel::<Result<Negotiated>>();
    let (close_tx, close_rx) = oneshot::channel::<()>();
    let join = thread::Builder::new()
        .name("luna-portal".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = res_tx.send(Err(CaptureError::Backend(e.to_string())));
                    return;
                }
            };
            rt.block_on(async move {
                match open(&req).await {
                    Ok((session, neg)) => {
                        let _ = res_tx.send(Ok(neg));
                        let _ = close_rx.await;
                        let _ = session.close().await;
                    }
                    Err(e) => {
                        let _ = res_tx.send(Err(e));
                    }
                }
            });
        })
        .map_err(|e| CaptureError::Backend(e.to_string()))?;
    let mut keeper = PortalKeeper {
        close: Some(close_tx),
        join: Some(join),
    };
    match res_rx.recv_timeout(wait) {
        Ok(Ok(n)) => Ok((keeper, n)),
        Ok(Err(e)) => {
            keeper.close();
            Err(e)
        }
        Err(_) => {
            keeper.close();
            Err(CaptureError::Backend(
                "диалог выбора источника не завершён вовремя".into(),
            ))
        }
    }
}

/// Какие опции SelectSources передаём. При корректном портале — все, пересечённые
/// с заявленными возможностями; при устаревшем кеше портала (пустые возможности)
/// пробуем по убыванию, пока портал не примет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Типы источников и режим курсора.
    Full,
    /// Только типы источников.
    TypesOnly,
    /// Ничего: решает портал.
    Bare,
}

async fn open(req: &VideoRequest) -> Result<(ashpd::desktop::Session<Screencast>, Negotiated)> {
    let proxy = Screencast::new().await.map_err(map_err)?;
    let avail_types = proxy.available_source_types().await.map_err(map_err)?;
    let avail_cursor = proxy.available_cursor_modes().await.map_err(map_err)?;
    tracing::debug!(
        ?avail_types,
        ?avail_cursor,
        version = proxy.version(),
        "ScreenCast портал"
    );

    let mut want_types = SourceType::empty();
    if req.sources.monitors {
        want_types |= SourceType::MONITOR;
    }
    if req.sources.windows {
        want_types |= SourceType::WINDOW;
    }
    if want_types.is_empty() {
        return Err(CaptureError::Unsupported(
            "не выбран ни один тип источника".into(),
        ));
    }

    let stale = avail_types.is_empty() || avail_cursor.is_empty();
    if stale {
        tracing::warn!(
            "xdg-desktop-portal сообщает пустые AvailableSourceTypes/AvailableCursorModes: \
             вероятно, он стартовал раньше бэкенда ScreenCast; перезапустите xdg-desktop-portal"
        );
    }
    let ladder: &[Level] = if stale {
        &[Level::Full, Level::TypesOnly, Level::Bare]
    } else {
        &[Level::Full]
    };
    let mut last = None;
    for &level in ladder {
        match attempt(
            &proxy,
            req,
            want_types,
            avail_types,
            avail_cursor,
            level,
            stale,
        )
        .await
        {
            Ok(ok) => {
                if level != Level::Full {
                    tracing::warn!(?level, "портал принял только урезанные опции");
                }
                return Ok(ok);
            }
            // Отмену пользователем и прочие ошибки старта не повторяем.
            Err(CaptureError::Backend(m)) if m.contains("InvalidArgument") => {
                tracing::debug!(?level, error = %m, "SelectSources отклонён, пробуем проще");
                last = Some(CaptureError::Backend(m));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| CaptureError::Backend("портал не принял параметры".into())))
}

async fn attempt(
    proxy: &Screencast,
    req: &VideoRequest,
    want_types: SourceType,
    avail_types: SourceType,
    avail_cursor: PCursor,
    level: Level,
    stale: bool,
) -> Result<(ashpd::desktop::Session<Screencast>, Negotiated)> {
    let mut opts = SelectSourcesOptions::default().set_multiple(false);
    if level != Level::Bare {
        let types = if stale {
            want_types
        } else {
            want_types & avail_types
        };
        if types.is_empty() {
            return Err(CaptureError::Unsupported(
                "портал не поддерживает запрошенные типы источников".into(),
            ));
        }
        opts = opts.set_sources(types);
    }
    if level == Level::Full {
        let want = match req.cursor {
            CursorMode::Hidden => PCursor::HIDDEN,
            CursorMode::Embedded => PCursor::EMBEDDED,
        };
        let mode = if stale || avail_cursor.contains(want) {
            want
        } else if avail_cursor.contains(PCursor::HIDDEN) {
            tracing::warn!(?want, "режим курсора недоступен, курсор будет скрыт");
            PCursor::HIDDEN
        } else {
            return Err(CaptureError::Unsupported(
                "портал не поддерживает режим курсора".into(),
            ));
        };
        opts = opts.set_cursor_mode(mode);
    }

    let session = proxy
        .create_session(Default::default())
        .await
        .map_err(map_err)?;
    let opts = opts
        .set_persist_mode(if req.remember_choice || req.restore_token.is_some() {
            PersistMode::ExplicitlyRevoked
        } else {
            PersistMode::DoNot
        })
        .set_restore_token(req.restore_token.as_deref());
    if let Err(e) = proxy.select_sources(&session, opts).await {
        let _ = session.close().await;
        return Err(map_err(e));
    }

    let started = proxy
        .start(&session, None, Default::default())
        .await
        .map_err(map_err)?
        .response()
        .map_err(map_err)?;
    let stream = started
        .streams()
        .first()
        .ok_or_else(|| CaptureError::Backend("портал не вернул ни одного потока".into()))?;
    let fd = proxy
        .open_pipe_wire_remote(&session, Default::default())
        .await
        .map_err(map_err)?;
    let kind = match stream.source_type() {
        Some(SourceType::MONITOR) => SourceKind::Monitor,
        Some(SourceType::WINDOW) => SourceKind::Window,
        _ => SourceKind::Unknown,
    };
    let neg = Negotiated {
        fd,
        node_id: stream.pipe_wire_node_id(),
        size: stream
            .size()
            .map(|(w, h)| (w.max(0) as u32, h.max(0) as u32)),
        kind,
        restore_token: started.restore_token().map(str::to_owned),
    };
    Ok((session, neg))
}
