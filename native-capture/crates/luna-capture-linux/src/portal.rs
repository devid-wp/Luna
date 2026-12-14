//! XDG Desktop Portal ScreenCast. Не залежить від композитора: вибір
//! монітора/вікна робить системний діалог порталу.
//!
//! Сесія порталу живе в окремому потоці з власним tokio-рантаймом і
//! закривається під час `stop()` (якщо її покинути — композитор припинить показ).
//!
//! Кожна сесія відкриває **власне** D-Bus-з'єднання й володіє ним.
//! Спільне з'єднання ashpd (`Screencast::new`) кешується в статичній змінній процесу, а
//! його задача читання сокета (zbus + tokio) запускається в рантаймі, де з'єднання
//! створено. Цей рантайм гине разом із потоком першої сесії, і всі наступні
//! виклики через кешоване з'єднання не отримують відповідей: другий діалог
//! вибору джерела ніколи не з'являвся. Тому `Screencast::new` тут не використовується.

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
            "xdg-desktop-portal не надає {i}; потрібен backend порталу з ScreenCast"
        )),
        E::Zbus(z) => CaptureError::ServiceUnavailable(format!("D-Bus: {z}")),
        other => CaptureError::Backend(format!("портал: {other}")),
    }
}

/// Блокується на діалозі вибору джерела (до `wait`).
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
                let mut close_rx = close_rx;
                // Закриття під час діалогу перериває узгодження: ф'ючерси й
                // з'єднання скидаються, портал бачить відхід клієнта й закриває діалог.
                let opened = tokio::select! {
                    r = async { open(&screencast().await?, &req).await } => r,
                    _ = &mut close_rx => return,
                };
                match opened {
                    Ok((session, neg)) => {
                        if res_tx.send(Ok(neg)).is_ok() {
                            let _ = close_rx.await;
                        }
                        let _ = session.close().await;
                    }
                    Err(e) => {
                        let _ = res_tx.send(Err(e));
                    }
                }
                // З'єднання цієї сесії закривається тут, разом із її рантаймом.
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
                "діалог вибору джерела не завершено вчасно".into(),
            ))
        }
    }
}

/// Які опції SelectSources передаємо. За коректного порталу — усі, перетнуті
/// із заявленими можливостями; за застарілого кешу порталу (порожні можливості)
/// пробуємо за спаданням, доки портал не прийме.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Типи джерел і режим курсора.
    Full,
    /// Лише типи джерел.
    TypesOnly,
    /// Нічого: вирішує портал.
    Bare,
}

/// Проксі ScreenCast на новому D-Bus-з'єднанні, що належить поточній сесії.
async fn screencast() -> Result<Screencast> {
    let connection = ashpd::zbus::Connection::session()
        .await
        .map_err(|e| CaptureError::ServiceUnavailable(format!("D-Bus: {e}")))?;
    Screencast::with_connection(connection)
        .await
        .map_err(map_err)
}

async fn open(
    proxy: &Screencast,
    req: &VideoRequest,
) -> Result<(ashpd::desktop::Session<Screencast>, Negotiated)> {
    let avail_types = proxy.available_source_types().await.map_err(map_err)?;
    let avail_cursor = proxy.available_cursor_modes().await.map_err(map_err)?;
    tracing::debug!(
        ?avail_types,
        ?avail_cursor,
        version = proxy.version(),
        "портал ScreenCast"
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
            "не обрано жодного типу джерела".into(),
        ));
    }

    let stale = avail_types.is_empty() || avail_cursor.is_empty();
    if stale {
        tracing::warn!(
            "xdg-desktop-portal повідомляє порожні AvailableSourceTypes/AvailableCursorModes: \
             ймовірно, він стартував раніше за backend ScreenCast; перезапустіть xdg-desktop-portal"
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
            proxy,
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
                    tracing::warn!(?level, "портал прийняв лише урізані опції");
                }
                return Ok(ok);
            }
            // Скасування користувачем та інші помилки запуску не повторюємо.
            Err(CaptureError::Backend(m)) if m.contains("InvalidArgument") => {
                tracing::debug!(?level, error = %m, "SelectSources відхилено, пробуємо простіше");
                last = Some(CaptureError::Backend(m));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| CaptureError::Backend("портал не прийняв параметри".into())))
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
                "портал не підтримує запитаних типів джерел".into(),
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
            tracing::warn!(?want, "режим курсора недоступний, курсор буде приховано");
            PCursor::HIDDEN
        } else {
            return Err(CaptureError::Unsupported(
                "портал не підтримує режим курсора".into(),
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
        .ok_or_else(|| CaptureError::Backend("портал не повернув жодного потоку".into()))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Регресія «другий діалог не відкривається»: кожна сесія порталу живе у
    /// власному потоці й рантаймі, і після загибелі попереднього рантайму наступна
    /// має отримати відповіді D-Bus. `CreateSession` діалогу не показує.
    /// Потрібні сесійна шина й xdg-desktop-portal зі ScreenCast:
    /// `cargo test -p luna-capture-linux -- --ignored portal`.
    #[test]
    #[ignore = "потрібні сесійна шина D-Bus і xdg-desktop-portal"]
    fn portal_answers_in_every_sequential_session() {
        for round in 1..=3 {
            let outcome = thread::spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(5), async {
                        let proxy = screencast().await?;
                        proxy.available_source_types().await.map_err(map_err)?;
                        let session = proxy
                            .create_session(Default::default())
                            .await
                            .map_err(map_err)?;
                        session.close().await.map_err(map_err)
                    })
                    .await
                })
            })
            .join()
            .unwrap();
            match outcome {
                Ok(r) => r.unwrap_or_else(|e| panic!("сесія {round}: {e}")),
                Err(_) => panic!("сесія {round}: портал не відповів за 5 с"),
            }
        }
    }
}
