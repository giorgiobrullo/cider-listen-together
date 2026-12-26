//! Serves the numbers for Prometheus at /metrics

use crate::stats::Stats;
use libp2p::metrics::Registry;
use parking_lot::RwLock;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing::{info, warn};

pub async fn serve(addr: SocketAddr, stats: Arc<RwLock<Stats>>, registry: Registry) {
    // The Tailscale address can come up after us
    let mut warned = false;
    let listener = loop {
        match TcpListener::bind(addr).await {
            Ok(listener) => break listener,
            Err(e) => {
                if !std::mem::replace(&mut warned, true) {
                    warn!("metrics: cannot listen on {addr} yet: {e}");
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    };
    info!("metrics on http://{addr}/metrics");

    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let mut body = stats.write().render(Instant::now());
        let _ = prometheus_client::encoding::text::encode(&mut body, &registry);
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                let mut request = [0; 1024];
                let _ = socket.read(&mut request).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            })
            .await;
        });
    }
}
