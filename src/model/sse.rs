// Minimal Server-Sent Events reader over a reqwest byte stream: yields each `data:` payload.

use super::ModelError;
use futures::StreamExt;

pub struct SseReader {
    stream: futures::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>,
    buf: Vec<u8>,
    data: String,
}

impl SseReader {
    pub fn new(resp: reqwest::Response) -> Self {
        Self {
            stream: resp.bytes_stream().boxed(),
            buf: Vec::with_capacity(8192),
            data: String::new(),
        }
    }

    /// Next complete event's data, or None at end of stream.
    pub async fn next(&mut self) -> Result<Option<String>, ModelError> {
        loop {
            while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end_matches(['\n', '\r']);
                if line.is_empty() {
                    if !self.data.is_empty() {
                        return Ok(Some(std::mem::take(&mut self.data)));
                    }
                } else if let Some(d) = line.strip_prefix("data:") {
                    if !self.data.is_empty() {
                        self.data.push('\n');
                    }
                    self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
                }
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => self.buf.extend_from_slice(&chunk),
                Some(Err(e)) => return Err(ModelError::Retryable(format!("stream: {e}"))),
                None => {
                    return Ok((!self.data.is_empty()).then(|| std::mem::take(&mut self.data)));
                }
            }
        }
    }
}
