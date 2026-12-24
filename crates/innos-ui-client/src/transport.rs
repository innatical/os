use futures::future::BoxFuture;
use http::{Request, Response};

pub type Reply = BoxFuture<'static, anyhow::Result<Response<Vec<u8>>>>;

/// Sends the client's requests to a server.
pub trait Transport: Send + Sync {
    fn send(&self, request: Request<Vec<u8>>) -> Reply;
}

#[cfg(feature = "gpui")]
impl Transport for std::sync::Arc<dyn http_client::HttpClient> {
    fn send(&self, request: Request<Vec<u8>>) -> Reply {
        use futures::AsyncReadExt;
        use http_client::{AsyncBody, HttpClient};

        let request = request.map(|body| match body.is_empty() {
            true => AsyncBody::empty(),
            false => AsyncBody::from(body),
        });
        let sent = HttpClient::send(&**self, request);
        Box::pin(async move {
            let (parts, mut body) = sent.await?.into_parts();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).await?;
            Ok(Response::from_parts(parts, bytes))
        })
    }
}
