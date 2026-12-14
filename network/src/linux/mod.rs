//! Linux: точка доступу через NetworkManager (якщо він керує Wi-Fi) або напряму
//! через hostapd (якщо NetworkManager немає). В обох випадках адреси роздає
//! власний DHCP Luna в помічнику `luna-net-helper`.

mod direct;
pub mod helper;
pub mod netlink;
mod nm;
mod process;
pub mod trust;

use std::sync::Arc;

use crate::{
    ActiveNetwork, NetFuture, NetworkBackend, NetworkCapabilities, NetworkConfig, NetworkError,
};

pub fn backend() -> Arc<dyn NetworkBackend> {
    Arc::new(Linux)
}

struct Linux;

/// Власника адаптера перевіряємо перед кожною операцією. Відмова D-Bus
/// за наявності ознак NetworkManager не дає дозволу перехоплювати адаптер.
async fn detect() -> Result<&'static dyn NetworkBackend, NetworkError> {
    let present = match zbus::Connection::system().await {
        Ok(conn) => {
            let dbus = zbus::proxy::Builder::<zbus::Proxy>::new(&conn)
                .destination("org.freedesktop.DBus")
                .path("/org/freedesktop/DBus")
                .interface("org.freedesktop.DBus")
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(service)?;
            dbus.call::<_, _, bool>("NameHasOwner", &("org.freedesktop.NetworkManager",))
                .await
                .map_err(service)?
        }
        Err(error) if std::path::Path::new("/run/NetworkManager").exists() => {
            return Err(service(error));
        }
        Err(error) => {
            tracing::warn!(%error,"Системна шина недоступна, перевіряємо hostapd");
            false
        }
    };
    if present {
        Ok(&nm::NmBackend)
    } else {
        Ok(&direct::DirectBackend)
    }
}
fn service(error: zbus::Error) -> NetworkError {
    NetworkError::ServiceUnavailable(error.to_string())
}

impl NetworkBackend for Linux {
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, NetworkError>> {
        Box::pin(async { detect().await?.capabilities().await })
    }
    fn start(
        &self,
        config: NetworkConfig,
        address: Option<std::net::Ipv4Addr>,
    ) -> NetFuture<'_, Result<Box<dyn ActiveNetwork>, NetworkError>> {
        Box::pin(async move { detect().await?.start(config, address).await })
    }
}
