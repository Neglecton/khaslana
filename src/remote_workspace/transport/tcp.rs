use super::{CONNECT, Deadline, DeviceRoute, POLL, Result, SshEndpoint, TIMEOUT, error};
use crate::proxy::tunnel;
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};

#[cfg(test)]
pub(super) use tunnel::{PROXY_AUTH, PROXY_TUNNEL};

const NETWORK_STEP: Duration = Duration::from_secs(5);

pub(super) fn open(
    endpoint: &SshEndpoint,
    route: &DeviceRoute,
    deadline: &Deadline<'_>,
) -> Result<std::net::TcpStream> {
    deadline.check()?;
    if let Some(proxy) = route.proxy() {
        let socket = tunnel::open(proxy, &endpoint.host, endpoint.port, Duration::from_secs(20), || deadline.check())?;
        socket.set_nonblocking(true).map_err(|_| error(CONNECT))?;
        return Ok(socket);
    }
    // 直连也复用网络执行器，取消时不等待后台系统 DNS 调用返回。
    tunnel::wait(async {
        let mut pending = std::pin::pin!(direct(endpoint));
        loop {
            deadline.check()?;
            if let Ok(result) = timeout(POLL, pending.as_mut()).await {
                deadline.check()?;
                return result;
            }
        }
    })
}

async fn direct(endpoint: &SshEndpoint) -> Result<std::net::TcpStream> {
    let addresses = timeout(NETWORK_STEP, tokio::net::lookup_host((endpoint.host.as_str(), endpoint.port)))
        .await.map_err(|_| error(TIMEOUT))?.map_err(|_| error(CONNECT))?;
    let mut last = CONNECT;
    for addr in addresses {
        match timeout(NETWORK_STEP, TcpStream::connect(addr)).await {
            // Tokio 交回的 std socket 保持非阻塞，继续由 libssh2 驱动。
            Ok(Ok(stream)) => return stream.into_std().map_err(|_| error(CONNECT)),
            Ok(Err(_)) => last = CONNECT,
            Err(_) => last = TIMEOUT,
        }
    }
    Err(error(last))
}
