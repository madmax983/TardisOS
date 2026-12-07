//! A minimal QMP client, for screendumps of the guest's framebuffer.
//!
//! QMP is QEMU's JSON control protocol. The harness starts QEMU with a QMP server on a
//! Unix socket ([`crate::qemu::QemuConfig::qmp_socket`]) and connects when it wants a
//! picture of the display. Serial output stays the test oracle; a screendump is
//! evidence for people.
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// How long [`QmpClient::connect`] keeps trying while QEMU creates its socket.
const CONNECT_PATIENCE: Duration = Duration::from_secs(30);

/// A QMP session in command mode.
#[derive(Debug)]
pub struct QmpClient {
    stream: BufReader<UnixStream>,
}

impl QmpClient {
    /// Connects to the QMP socket of a running QEMU and negotiates capabilities.
    ///
    /// QEMU creates the socket shortly after it starts, so a missing socket is retried
    /// for up to 30 seconds.
    ///
    /// # Errors
    ///
    /// When the socket does not appear, or the peer does not speak QMP.
    pub async fn connect(socket: &Path) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + CONNECT_PATIENCE;
        let stream = loop {
            match UnixStream::connect(socket).await {
                Ok(stream) => break stream,
                Err(error) if tokio::time::Instant::now() < deadline => {
                    drop(error);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("connecting to QMP at {}", socket.display()));
                }
            }
        };
        let mut client = Self {
            stream: BufReader::new(stream),
        };
        let greeting = client.read_message().await?;
        if greeting.get("QMP").is_none() {
            bail!("expected the QMP greeting, got {greeting}");
        }
        client.execute("qmp_capabilities", None).await?;
        Ok(client)
    }

    /// Reads one JSON message.
    async fn read_message(&mut self) -> Result<Value> {
        let mut line = String::new();
        let read = self
            .stream
            .read_line(&mut line)
            .await
            .context("reading from QMP")?;
        if read == 0 {
            bail!("QMP closed the connection");
        }
        serde_json::from_str(&line).with_context(|| format!("QMP sent {line:?}"))
    }

    /// Runs one command and returns its `return` value. Asynchronous events that
    /// arrive before the reply are skipped.
    ///
    /// # Errors
    ///
    /// When the connection fails or QEMU answers with an error.
    pub async fn execute(&mut self, command: &str, arguments: Option<Value>) -> Result<Value> {
        let mut request = json!({ "execute": command });
        if let Some(arguments) = arguments {
            request["arguments"] = arguments;
        }
        let mut text = request.to_string();
        text.push('\n');
        self.stream
            .get_mut()
            .write_all(text.as_bytes())
            .await
            .with_context(|| format!("sending {command} to QMP"))?;
        loop {
            let mut message = self.read_message().await?;
            if let Some(result) = message.get_mut("return") {
                return Ok(result.take());
            }
            if let Some(error) = message.get("error") {
                bail!("QMP command {command} failed: {error}");
            }
        }
    }

    /// Writes the guest's display to `file` as a PPM image.
    ///
    /// QEMU writes the file itself, so the path must be absolute or relative to QEMU's
    /// working directory.
    ///
    /// # Errors
    ///
    /// When QEMU refuses or the connection fails.
    pub async fn screendump(&mut self, file: &Path) -> Result<()> {
        let filename = file
            .to_str()
            .with_context(|| format!("{} is not UTF-8", file.display()))?;
        self.execute("screendump", Some(json!({ "filename": filename })))
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::UnixListener;

    use super::*;

    /// Serves one QMP connection: the greeting, then one scripted reply per request.
    /// Returns the requests it received.
    async fn serve(listener: UnixListener, greeting: &str, replies: &[&str]) -> Vec<Value> {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        stream
            .get_mut()
            .write_all(greeting.as_bytes())
            .await
            .unwrap();
        let mut requests = Vec::new();
        for reply in replies {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap() == 0 {
                break;
            }
            requests.push(serde_json::from_str(&line).unwrap());
            stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
        requests
    }

    const GREETING: &str = "{\"QMP\": {\"version\": {}, \"capabilities\": []}}\n";
    const OK: &str = "{\"return\": {}}\n";

    #[tokio::test]
    async fn a_screendump_is_negotiated_and_requested() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        // The reply to the screendump is preceded by an asynchronous event.
        let with_event = "{\"event\": \"RESUME\", \"timestamp\": {}}\n{\"return\": {}}\n";
        let server =
            tokio::spawn(async move { serve(listener, GREETING, &[OK, with_event]).await });

        let mut client = QmpClient::connect(&socket).await.unwrap();
        client.screendump(Path::new("/tmp/shot.ppm")).await.unwrap();
        drop(client);

        let requests = server.await.unwrap();
        assert_eq!(requests[0], json!({ "execute": "qmp_capabilities" }));
        assert_eq!(
            requests[1],
            json!({ "execute": "screendump", "arguments": { "filename": "/tmp/shot.ppm" } })
        );
    }

    #[tokio::test]
    async fn an_error_reply_fails_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let error = "{\"error\": {\"class\": \"GenericError\", \"desc\": \"no display\"}}\n";
        let server = tokio::spawn(async move { serve(listener, GREETING, &[OK, error]).await });

        let mut client = QmpClient::connect(&socket).await.unwrap();
        let message = client
            .screendump(Path::new("/tmp/shot.ppm"))
            .await
            .unwrap_err()
            .to_string();
        assert!(message.contains("no display"), "{message}");
        // The server is gone after its script: the next command sees the closed socket.
        server.await.unwrap();
        let message = client.execute("query-status", None).await.unwrap_err();
        assert!(format!("{message:#}").contains("QMP"), "{message:#}");
    }

    #[tokio::test]
    async fn a_peer_that_is_not_qmp_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (name, greeting) in [("json", "{\"hello\": 1}\n"), ("text", "220 smtp ready\n")] {
            let socket = dir.path().join(name);
            let listener = UnixListener::bind(&socket).unwrap();
            let server = tokio::spawn(async move { serve(listener, greeting, &[]).await });
            assert!(QmpClient::connect(&socket).await.is_err());
            server.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_socket_that_never_appears_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let error = QmpClient::connect(&dir.path().join("absent.sock"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("absent.sock"));
    }

    #[tokio::test]
    async fn a_path_that_is_not_utf8_is_refused_before_any_command() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move { serve(listener, GREETING, &[OK]).await });
        let mut client = QmpClient::connect(&socket).await.unwrap();
        let odd = Path::new(std::ffi::OsStr::from_bytes(&[0xff, b'x']));
        assert!(client.screendump(odd).await.is_err());
        drop(client);
        assert_eq!(server.await.unwrap().len(), 1);
    }
}
