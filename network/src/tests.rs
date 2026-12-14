//! Життєвий цикл [`NetworkManager`] на підробленому backend'і.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[derive(Default)]
struct Fake {
    hold: bool,
    fail_caps: Option<NetworkError>,
    fail_start: Option<NetworkError>,
    started: AtomicUsize,
    stopped: Arc<AtomicUsize>,
    /// Відправник подій останньої мережі (імітація помічника).
    events: Mutex<Option<mpsc::UnboundedSender<NetworkEvent>>>,
}

struct FakeActive {
    info: NetworkInfo,
    stopped: Arc<AtomicUsize>,
    events: Option<mpsc::UnboundedReceiver<NetworkEvent>>,
}

impl ActiveNetwork for FakeActive {
    fn info(&self) -> &NetworkInfo {
        &self.info
    }
    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<NetworkEvent>> {
        self.events.take()
    }
    fn stop(self: Box<Self>) -> NetFuture<'static, Result<Option<bool>, NetworkError>> {
        self.stopped.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Some(true)) })
    }
}

impl NetworkBackend for Fake {
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, NetworkError>> {
        let r = match &self.fail_caps {
            Some(e) => Err(e.clone()),
            None => Ok(NetworkCapabilities {
                backend: "fake",
                interface: "wlan-fake".into(),
                current: None,
                needs_admin: false,
            }),
        };
        Box::pin(async move { r })
    }

    fn start(
        &self,
        config: NetworkConfig,
        address: Option<Ipv4Addr>,
    ) -> NetFuture<'_, Result<Box<dyn ActiveNetwork>, NetworkError>> {
        Box::pin(async move {
            let address = address.ok_or(NetworkError::AddressConflict)?;
            if let Some(e) = &self.fail_start {
                return Err(e.clone());
            }
            self.started.fetch_add(1, Ordering::SeqCst);
            if self.hold {
                std::future::pending::<()>().await;
            }
            let (tx, rx) = mpsc::unbounded_channel();
            *self.events.lock().unwrap() = Some(tx);
            Ok(Box::new(FakeActive {
                info: NetworkInfo {
                    ssid: config.ssid,
                    interface: "wlan-fake".into(),
                    address,
                },
                stopped: self.stopped.clone(),
                events: Some(rx),
            }) as Box<dyn ActiveNetwork>)
        })
    }
}

fn manager(fake: Fake) -> (NetworkManager, Arc<Fake>) {
    let fake = Arc::new(fake);
    (NetworkManager::new(fake.clone()), fake)
}

fn drain_states(rx: &mut broadcast::Receiver<NetworkEvent>) -> Vec<NetworkState> {
    let mut v = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let NetworkEvent::State(s) = ev {
            v.push(s);
        }
    }
    v
}

#[tokio::test]
async fn lifecycle_goes_through_all_states() {
    let (m, fake) = manager(Fake::default());
    let mut rx = m.subscribe();
    let session = m
        .start(NetworkConfig::for_new_session().unwrap())
        .await
        .unwrap();
    assert_eq!(session.info().ssid, DEFAULT_SSID);
    assert!(matches!(m.state(), NetworkState::Ready(_)));
    assert_eq!(session.stop().await.unwrap(), Some(true));
    assert_eq!(m.state(), NetworkState::Stopped);
    assert_eq!(fake.stopped.load(Ordering::SeqCst), 1);
    let states = drain_states(&mut rx);
    let names: Vec<_> = states
        .iter()
        .map(|s| format!("{s:?}").split('(').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "Checking",
            "Preparing",
            "Starting",
            "Ready",
            "Stopping",
            "Stopped"
        ]
    );
}

#[tokio::test]
async fn second_network_is_refused_and_restart_works() {
    let (m, fake) = manager(Fake::default());
    let first = m
        .start(NetworkConfig::for_new_session().unwrap())
        .await
        .unwrap();
    assert_eq!(
        m.start(NetworkConfig::for_new_session().unwrap())
            .await
            .err(),
        Some(NetworkError::AdapterBusy)
    );
    assert_eq!(m.check().await.err(), Some(NetworkError::AdapterBusy));
    first.stop().await.unwrap();
    let second = m
        .start(NetworkConfig::for_new_session().unwrap())
        .await
        .unwrap();
    second.stop().await.unwrap();
    assert_eq!(fake.started.load(Ordering::SeqCst), 2);
    assert_eq!(fake.stopped.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn errors_end_in_error_state_and_allow_retry() {
    let (m, _) = manager(Fake {
        fail_caps: Some(NetworkError::UnsupportedAdapter("wlan0".into())),
        ..Default::default()
    });
    let e = m
        .start(NetworkConfig::for_new_session().unwrap())
        .await
        .err()
        .unwrap();
    assert_eq!(e, NetworkError::UnsupportedAdapter("wlan0".into()));
    assert_eq!(m.state(), NetworkState::Error(e));
    // Помилка не блокує наступну спробу.
    assert!(m.check().await.is_err());

    let (m, fake) = manager(Fake {
        fail_start: Some(NetworkError::PermissionDenied),
        ..Default::default()
    });
    assert_eq!(
        m.start(NetworkConfig::for_new_session().unwrap())
            .await
            .err(),
        Some(NetworkError::PermissionDenied)
    );
    assert_eq!(fake.stopped.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn invalid_password_is_rejected_before_touching_the_system() {
    let (m, fake) = manager(Fake::default());
    let cfg = NetworkConfig {
        password: zeroize::Zeroizing::new("short".to_owned()),
        ..NetworkConfig::for_new_session().unwrap()
    };
    assert!(m.start(cfg).await.is_err());
    assert_eq!(fake.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dropped_session_stops_network() {
    let (m, fake) = manager(Fake::default());
    drop(
        m.start(NetworkConfig::for_new_session().unwrap())
            .await
            .unwrap(),
    );
    for _ in 0..100 {
        if m.state() == NetworkState::Stopped {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(m.state(), NetworkState::Stopped);
    assert_eq!(fake.stopped.load(Ordering::SeqCst), 1);
    assert!(
        m.start(NetworkConfig::for_new_session().unwrap())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn backend_events_reach_subscribers_only_while_ready() {
    let (m, fake) = manager(Fake::default());
    let mut rx = m.subscribe();
    let session = m
        .start(NetworkConfig::for_new_session().unwrap())
        .await
        .unwrap();
    drain_states(&mut rx);
    let tx = fake.events.lock().unwrap().clone().unwrap();
    let ip = Ipv4Addr::new(192, 168, 50, 10);
    tx.send(NetworkEvent::ClientConnected(ip)).unwrap();
    // Аварія помічника.
    tx.send(NetworkEvent::Lost).unwrap();
    let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, NetworkEvent::ClientConnected(ip));
    let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, NetworkEvent::Lost);
    session.stop().await.unwrap();
    drain_states(&mut rx);
    // Після зупинки (помічник штатно закрив канал) — тиша.
    let _ = tx.send(NetworkEvent::Lost);
    tokio::task::yield_now().await;
    assert!(rx.try_recv().is_err());
}

#[test]
fn password_is_not_in_debug_output() {
    let config = NetworkConfig::for_new_session().unwrap();
    let s = format!("{config:?}");
    assert!(!s.contains(config.password.as_str()));
    // Кожна мережа заняття отримує власний пароль.
    let other = NetworkConfig::for_new_session().unwrap();
    assert_ne!(config.password, other.password);
}

#[test]
fn consent_is_bound_to_adapter_and_connection() {
    let mut cfg = NetworkConfig::for_new_session().unwrap();
    assert_eq!(
        cfg.check_consent("wifi", Some("a")),
        Err(NetworkError::AdapterBusy)
    );
    cfg.consent = Some(("wifi".into(), "a".into()));
    assert!(cfg.check_consent("wifi", Some("a")).is_ok());
    assert!(cfg.check_consent("wifi", Some("b")).is_err());
    assert!(cfg.check_consent("other", Some("a")).is_err());
}

#[tokio::test]
async fn cancel_and_competing_start_release_claim() {
    let (m, fake) = manager(Fake {
        hold: true,
        ..Default::default()
    });
    let other = m.clone();
    let task =
        tokio::spawn(async move { other.start(NetworkConfig::for_new_session().unwrap()).await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while fake.started.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        m.start(NetworkConfig::for_new_session().unwrap())
            .await
            .err(),
        Some(NetworkError::AdapterBusy)
    );
    m.cancel_start();
    assert_eq!(task.await.unwrap().err(), Some(NetworkError::Cancelled));
    assert!(m.check().await.is_ok());
    assert_eq!(fake.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn dropped_start_releases_claim() {
    let (m, _) = manager(Fake {
        hold: true,
        ..Default::default()
    });
    let other = m.clone();
    let task =
        tokio::spawn(async move { other.start(NetworkConfig::for_new_session().unwrap()).await });
    tokio::task::yield_now().await;
    task.abort();
    assert!(task.await.is_err());
    assert!(m.check().await.is_ok());
}
