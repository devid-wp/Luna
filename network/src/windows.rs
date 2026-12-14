//! Mobile Hotspot. Усі виклики одного менеджера виконуються в одному потоці WinRT.
//! Системний механізм tethering керує адресами та DHCP.
use crate::{
    ActiveNetwork, DhcpService, InterfaceManager, NetFuture, NetworkBackend, NetworkCapabilities,
    NetworkConfig, NetworkError as Error, NetworkEvent, NetworkInfo,
};
use std::{net::Ipv4Addr, time::Duration};
use tokio::sync::{mpsc, oneshot};
use windows::{
    Networking::{
        Connectivity::NetworkInformation,
        NetworkOperators::{
            NetworkOperatorTetheringAccessPointConfiguration as Configuration,
            NetworkOperatorTetheringManager as Manager, TetheringCapability as Capability,
            TetheringOperationStatus as Status, TetheringOperationalState as State,
        },
    },
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::HSTRING,
};

pub struct HotspotBackend;
fn failed(e: windows::core::Error) -> Error {
    if e.code().0 as u32 == 0x80070005 {
        return Error::PermissionDenied;
    }
    Error::AccessPointStartFailed(format!("WinRT 0x{:08X}", e.code().0))
}
struct Apartment;
impl Apartment {
    fn enter() -> Result<Self, Error> {
        // SAFETY: виклик у робочому потоці, парний виклик у Drop.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(failed)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: той самий потік, ініціалізація відбулася.
        unsafe { RoUninitialize() }
    }
}

fn manager() -> Result<Manager, Error> {
    let all = NetworkInformation::GetConnectionProfiles().map_err(failed)?;
    let mut profiles = Vec::new();
    match NetworkInformation::GetInternetConnectionProfile() {
        Ok(profile) => profiles.push(profile),
        Err(error) => {
            tracing::debug!(%error,"Профіль інтернету недоступний, перевіряємо локальні профілі")
        }
    }
    for i in 0..all.Size().map_err(failed)? {
        profiles.push(all.GetAt(i).map_err(failed)?);
    }
    let mut reason =
        Error::ServiceUnavailable("Windows не надала профіль для спільного доступу".into());
    for profile in profiles {
        match Manager::GetTetheringCapabilityFromConnectionProfile(&profile).map_err(failed)? {
            Capability::Enabled => {
                let m = Manager::CreateFromConnectionProfile(&profile).map_err(failed)?;
                if m.TetheringOperationalState().map_err(failed)? != State::Off {
                    return Err(Error::AdapterBusy);
                }
                return Ok(m);
            }
            Capability::DisabledByHardwareLimitation => {
                reason = Error::UnsupportedAdapter("Wi-Fi".into())
            }
            Capability::DisabledByGroupPolicy | Capability::DisabledBySystemCapability => {
                reason = Error::PermissionDenied
            }
            other => reason = Error::AccessPointStartFailed(format!("Windows: {}", other.0)),
        }
    }
    Err(reason)
}

// Тайм-аут обмежує кожну операцію WinRT і надсилає запит на її скасування.
macro_rules! operation {
    ($op:expr)=>{{
        let op=$op.map_err(failed)?;
        match tokio::time::timeout(Duration::from_secs(25),op.clone()).await {
            Ok(result)=>result.map_err(failed),
            Err(_)=>{
                if let Err(error)=op.Cancel(){tracing::warn!(%error,"Windows не скасувала операцію");}
                Err(Error::Timeout)
            }
        }
    }}
}

struct WinHotspot {
    info: NetworkInfo,
    events: Option<mpsc::UnboundedReceiver<NetworkEvent>>,
    stop: oneshot::Sender<()>,
    finished: oneshot::Receiver<Result<(), Error>>,
}

impl NetworkBackend for HotspotBackend {
    fn dhcp(&self) -> DhcpService {
        DhcpService::System
    }
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, Error>> {
        Box::pin(async {
            tokio::task::spawn_blocking(|| {
                let _apt = Apartment::enter()?;
                manager()?;
                Ok(NetworkCapabilities {
                    backend: "windows-hotspot",
                    interface: "Wi-Fi".into(),
                    current: None,
                    needs_admin: false,
                })
            })
            .await
            .map_err(|e| Error::ServiceUnavailable(e.to_string()))?
        })
    }
    fn start(
        &self,
        config: NetworkConfig,
        _: Option<Ipv4Addr>,
    ) -> NetFuture<'_, Result<Box<dyn ActiveNetwork>, Error>> {
        Box::pin(async move {
            let owner = crate::AP_OWNER.try_lock().map_err(|_| Error::AdapterBusy)?;
            let (ready, rx) = oneshot::channel();
            let (stop, cancel) = oneshot::channel();
            let (events, updates) = mpsc::unbounded_channel();
            let (finished, done) = oneshot::channel();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .map_err(|e| Error::ServiceUnavailable(e.to_string()))?;
            std::thread::Builder::new()
                .name("luna-winrt".into())
                .spawn(move || {
                    let _owner = owner;
                    let result = runtime.block_on(run(config, ready, cancel, events));
                    if let Err(error) = &result {
                        tracing::error!(%error,"Завершення служби Mobile Hotspot");
                    }
                    let _ = finished.send(result);
                })
                .map_err(|e| Error::ServiceUnavailable(e.to_string()))?;
            let info = match rx.await {
                Ok(info) => info,
                Err(_) => {
                    done.await.map_err(|_| Error::NetworkLost)??;
                    return Err(Error::NetworkLost);
                }
            };
            Ok(Box::new(WinHotspot {
                info,
                events: Some(updates),
                stop,
                finished: done,
            }) as Box<dyn ActiveNetwork>)
        })
    }
}

/// Не вгадуємо адресу ICS. Неоднозначна зміна адаптерів блокує показ QR.
async fn find_hotspot(before: &[crate::Interface]) -> Result<crate::Interface, Error> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tick.tick().await;
        let mut candidates = InterfaceManager::active()?
            .into_iter()
            .filter(|i| i.wifi && i.network.ip.is_private() && !before.contains(i));
        if let Some(found) = candidates.next() {
            if candidates.next().is_some() {
                return Err(Error::AddressConflict);
            }
            return Ok(found);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::AddressConfigurationFailed(
                "Windows не надала однозначну адресу точки доступу".into(),
            ));
        }
    }
}

async fn run(
    config: NetworkConfig,
    ready: oneshot::Sender<NetworkInfo>,
    mut cancel: oneshot::Receiver<()>,
    events: mpsc::UnboundedSender<NetworkEvent>,
) -> Result<(), Error> {
    let _apt = Apartment::enter()?;
    let m = manager()?;
    let before = InterfaceManager::active()?;
    let previous = m.GetCurrentAccessPointConfiguration().map_err(failed)?;
    let ap = Configuration::new().map_err(failed)?;
    ap.SetSsid(&HSTRING::from(config.ssid.as_str()))
        .map_err(failed)?;
    ap.SetPassphrase(&HSTRING::from(config.password.as_str()))
        .map_err(failed)?;
    let mut started = false;
    let result = async {
        operation!(m.ConfigureAccessPointAsync(&ap))?;
        if cancel.try_recv().is_err_and(|e| e == oneshot::error::TryRecvError::Closed) {
            return Err(Error::Cancelled);
        }
        let status = operation!(m.StartTetheringAsync())?.Status().map_err(failed)?;
        match status {
            Status::Success => started = true,
            Status::AlreadyOn | Status::OperationInProgress => return Err(Error::AdapterBusy),
            Status::WiFiDeviceOff => return Err(Error::WifiDisabled),
            _ => return Err(Error::AccessPointStartFailed(format!("Windows: {}", status.0))),
        }
        let actual = m.GetCurrentAccessPointConfiguration().map_err(failed)?;
        let ssid = actual.Ssid().map_err(failed)?.to_string_lossy();
        if ssid != config.ssid || actual.Passphrase().map_err(failed)? != config.password.as_str() {
            return Err(Error::AccessPointStartFailed("Windows змінила параметри мережі".into()));
        }
        let interface = tokio::select! {
            _ = &mut cancel => return Err(Error::Cancelled),
            result = find_hotspot(&before) => result?,
        };
        ready.send(NetworkInfo { ssid, interface: interface.name, address: interface.network.ip })
            .map_err(|_| Error::Cancelled)?;
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = &mut cancel => return Ok(()),
                _ = tick.tick() => {
                    if m.TetheringOperationalState().map_err(failed)? != State::On {
                        started = false;
                        return Err(Error::NetworkLost);
                    }
                    let count = m.GetTetheringClients().and_then(|list| list.Size()).map_err(failed)?;
                    if events.send(NetworkEvent::ClientCount(count)).is_err() {
                        return Err(Error::Cancelled);
                    }
                }
            }
        }
    }.await;
    if result.is_err() && events.send(NetworkEvent::Lost).is_err() {
        tracing::debug!("Спостерігач уже завершився");
    }
    if started {
        let status = operation!(m.StopTetheringAsync())?
            .Status()
            .map_err(failed)?;
        if status != Status::Success {
            return Err(Error::CleanupFailed(format!("Windows: {}", status.0)));
        }
    }
    if m.TetheringOperationalState().map_err(failed)? == State::Off {
        operation!(m.ConfigureAccessPointAsync(&previous))
            .map_err(|e| Error::CleanupFailed(e.to_string()))?;
    }
    result
}

impl ActiveNetwork for WinHotspot {
    fn info(&self) -> &NetworkInfo {
        &self.info
    }
    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<NetworkEvent>> {
        self.events.take()
    }
    fn stop(self: Box<Self>) -> NetFuture<'static, Result<Option<bool>, Error>> {
        Box::pin(async move {
            if self.stop.send(()).is_err() {
                tracing::warn!("Потік WinRT уже завершився");
            }
            self.finished
                .await
                .map_err(|e| Error::CleanupFailed(e.to_string()))??;
            Ok(None)
        })
    }
}
