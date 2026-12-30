//! The HTTP client against servers that misbehave.

use std::time::Duration;

use bytes::Bytes;
use speichr_agent::server_client::ServerClient;
use speichr_protocol::StorePath;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

use crate::common::Fixture;

#[tokio::test]
async fn an_upload_to_a_server_that_takes_the_nar_and_never_answers_ends_with_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    // Reads everything the client sends and never writes
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("the client connects");
        let mut sink = [0_u8; 1024];
        while stream.read(&mut sink).await.is_ok_and(|read| read > 0) {}
    });
    let fixture = Fixture::new();
    let client = ServerClient::from_settings(&fixture.settings(&url, "speichr_token"))
        .expect("the client")
        .with_request_timeout(Duration::from_millis(200));
    let path: StorePath = "/nix/store/9wr3gaww7d6rg7dx43qaicpxagmv8x4l-hello-2.12.3"
        .parse()
        .expect("a store path");
    let nar = futures::stream::iter([Ok(Bytes::from_static(b"the NAR"))]);

    // A client that waits for ever fails the test instead of hanging it
    let result = tokio::time::timeout(Duration::from_secs(10), client.upload(&path, nar))
        .await
        .expect("the upload ends");

    let error = result.expect_err("nobody answered");
    assert!(error.to_string().contains("did not answer"), "{error}");
    server.abort();
}
