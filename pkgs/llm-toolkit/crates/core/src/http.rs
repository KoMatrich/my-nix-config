//! The one HTTP client the modules share (upstream proxying, model download,
//! talking to the local llama-server).

use bytes::Bytes;
use http_body_util::Full;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::rt::TokioExecutor;

pub type Client = HyperClient<HttpsConnector<HttpConnector>, Full<Bytes>>;

/// HTTP/1.1 over `http://` or `https://` (Mozilla's bundled roots, so there is
/// no dependence on a CA path that differs between a shell and a systemd unit).
///
/// No idle connections are kept: a pooled socket the far end already closed
/// shows up as a spurious error, and a new connection is nothing next to an LLM
/// call. It also means an idle daemon holds no sockets.
pub fn client() -> Client {
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_or_http()
        .enable_http1()
        .build();
    HyperClient::builder(TokioExecutor::new()).pool_max_idle_per_host(0).build(connector)
}
