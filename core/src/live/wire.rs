//! The transport port for a live caption lane: one WebSocket connection to the realtime service,
//! abstracted so tests can stand in an in-memory duplex service without real sockets.

use crate::rt::http::{ProxyTarget, connect_endpoint, connect_endpoint_via};
use crate::rt::supervise::End;
use futures_util::{Sink, Stream};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio_tungstenite::client_async_tls;
use tokio_tungstenite::tungstenite::{Error, Message};

/// A boxed, `Send` future returned by `Dial`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One connection to the realtime service, as a lane uses it.
pub trait Socket:
    Stream<Item = Result<Message, Error>> + Sink<Message, Error = Error> + Send + Unpin
{
}

impl<T> Socket for T where
    T: Stream<Item = Result<Message, Error>> + Sink<Message, Error = Error> + Send + Unpin
{
}

/// An opened realtime connection behind a trait object.
pub type Wire = Box<dyn Socket>;

/// Opens one connection to `endpoint`. The lane wraps calls in its own connect timeout.
pub type Dial = Arc<dyn Fn(&str) -> BoxFuture<'static, Result<Wire, End>> + Send + Sync>;

/// The real transport port: connects via system/env proxy or Happy Eyeballs TCP and upgrades
/// TLS + WebSocket (`tokio_tungstenite::client_async_tls`).
pub fn dial() -> Dial {
    Arc::new(|endpoint: &str| {
        let endpoint = endpoint.to_owned();
        Box::pin(async move {
            let stream = connect_endpoint(endpoint.as_str()).await?;
            let (ws, _) = client_async_tls(endpoint.as_str(), stream)
                .await
                .map_err(|_| End::Retry("connect"))?;
            Ok(Box::new(ws) as Wire)
        })
    })
}

/// Connects WebSocket endpoints through an explicit [`ProxyTarget`] (`HTTP CONNECT` or `SOCKS5`).
pub fn dial_with_proxy(proxy: ProxyTarget) -> Dial {
    Arc::new(move |endpoint: &str| {
        let endpoint = endpoint.to_owned();
        let proxy = proxy.clone();
        Box::pin(async move {
            let stream = connect_endpoint_via(endpoint.as_str(), &proxy).await?;
            let (ws, _) = client_async_tls(endpoint.as_str(), stream)
                .await
                .map_err(|_| End::Retry("connect"))?;
            Ok(Box::new(ws) as Wire)
        })
    })
}
