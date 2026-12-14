//! Flush each SSE event independently. HTTP/1.0 needs a known content length,
//! so retain the buffered response path for those clients.
use std::io::{self, Write};

use serde_json::Value;
use tiny_http::{HTTPVersion, Header, Request, Response};

use super::{cors_headers_header, cors_methods_header, cors_origin_header};

pub(super) enum Stream {
    Live(Box<dyn Write + Send>),
    Buffered(Box<Request>, String),
}

impl Stream {
    pub(super) fn start(request: Request) -> io::Result<Self> {
        if request.http_version() != &HTTPVersion(1, 1) {
            return Ok(Self::Buffered(Box::new(request), String::new()));
        }
        // tiny_http's normal Response writer coalesces small chunks. Use its
        // ordered writer directly so small token deltas reach the client now.
        let mut writer = request.into_writer();
        write!(
            writer,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\n{}\r\n{}\r\n{}\r\n\r\n",
            cors_origin_header(),
            cors_methods_header(),
            cors_headers_header()
        )?;
        writer.flush()?;
        Ok(Self::Live(writer))
    }

    fn frame(&mut self, frame: &str) -> io::Result<()> {
        match self {
            Self::Live(writer) => {
                write!(writer, "{:x}\r\n{frame}\r\n", frame.len())?;
                writer.flush()
            }
            Self::Buffered(_, body) => {
                body.push_str(frame);
                Ok(())
            }
        }
    }

    pub(super) fn event(&mut self, payload: Value) -> io::Result<()> {
        self.frame(&format!("data: {payload}\n\n"))
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
        self.frame("data: [DONE]\n\n")?;
        match self {
            Self::Live(mut writer) => {
                writer.write_all(b"0\r\n\r\n")?;
                writer.flush()
            }
            Self::Buffered(request, body) => request.respond(
                Response::from_string(body)
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap())
                    .with_header(Header::from_bytes("Cache-Control", "no-cache").unwrap())
                    .with_header(cors_origin_header())
                    .with_header(cors_methods_header())
                    .with_header(cors_headers_header()),
            ),
        }
    }
}
