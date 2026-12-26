#[cfg(target_os = "macos")]
use crate::macos::http as system;
#[cfg(windows)]
use crate::windows::http as system;
use std::fmt;
use std::io::{self, Write};
use std::time::Duration;

pub(crate) const PROGRAM: &str = "Hoardling";
/// The longest wait for the other side to say anything at all.
pub(crate) const SILENCE: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum HttpError {
    NotHttps,
    /// Sent on to an address that is not https, or sent on too often.
    Redirect,
    Status(u32),
    TooLarge,
    Timeout,
    Write(io::Error),
    Failed(String),
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::NotHttps => write!(f, "only https addresses are allowed"),
            HttpError::Redirect => write!(f, "the server passed us on to an unsafe address"),
            HttpError::Status(code) => write!(f, "the server answered with status {code}"),
            HttpError::TooLarge => write!(f, "the reply is too large"),
            HttpError::Timeout => write!(f, "the server took too long"),
            HttpError::Write(e) => write!(f, "cannot store the reply: {e}"),
            HttpError::Failed(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for HttpError {}

/// Writes at most `max` bytes to `out`. After an error, what was written is
/// incomplete. Blocks, so call it from a worker thread.
pub fn get(url: &str, max: u64, out: &mut dyn Write) -> Result<(), HttpError> {
    if !url.starts_with("https://") {
        return Err(HttpError::NotHttps);
    }
    system::fetch(url, time_limit(max), &mut Body { out, left: max })
}

// A minute, and enough on top for a full reply at 16 KiB a second. Windows
// only looks at it once an answer has begun, so slow redirects can take longer.
fn time_limit(max: u64) -> Duration {
    Duration::from_secs(60 + max / (16 * 1024))
}

pub(crate) struct Body<'a> {
    out: &'a mut dyn Write,
    left: u64,
}

impl Body<'_> {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<(), HttpError> {
        self.left = self
            .left
            .checked_sub(bytes.len() as u64)
            .ok_or(HttpError::TooLarge)?;
        self.out.write_all(bytes).map_err(HttpError::Write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    // Answers one connection after another and returns the requests it saw.
    fn serve<F>(count: usize, answer: F) -> (String, JoinHandle<Vec<String>>)
    where
        F: Fn(usize, &mut TcpStream) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/file", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            (0..count)
                .map(|i| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let request = read_head(&mut stream);
                    answer(i, &mut stream);
                    request
                })
                .collect()
        });
        (address, server)
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    fn send(stream: &mut TcpStream, text: &str) {
        let _ = stream.write_all(text.as_bytes());
    }

    fn fetch(url: &str, max: u64, limit: Duration) -> (Vec<u8>, Result<(), HttpError>) {
        let mut out = Vec::new();
        let result = system::fetch(
            url,
            limit,
            &mut Body {
                out: &mut out,
                left: max,
            },
        );
        (out, result)
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn plain_http_is_refused() {
        for url in [
            "http://127.0.0.1:1/",
            "ftp://127.0.0.1/",
            "",
            "file:///etc/hosts",
        ] {
            let result = get(url, 10, &mut Vec::new());
            assert!(matches!(result, Err(HttpError::NotHttps)), "{url}");
        }
    }

    #[test]
    fn request_names_only_the_program() {
        let (url, server) = serve(1, |_, stream| {
            send(stream, "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        });
        let (body, result) = fetch(&url, 5, LONG);
        result.unwrap();
        assert_eq!(body, b"hello");

        let request = server.join().unwrap().remove(0);
        for line in request.lines().skip(1).filter(|line| !line.is_empty()) {
            let (name, value) = line.split_once(": ").unwrap();
            match name.to_ascii_lowercase().as_str() {
                "host" | "connection" => {}
                "accept" | "accept-language" => assert_eq!(value, "*/*", "{line}"),
                "accept-encoding" => assert_eq!(value, "identity"),
                "user-agent" => assert_eq!(value, PROGRAM),
                _ => panic!("unexpected header: {line}"),
            }
        }
        assert!(request.contains("Hoardling"));
    }

    #[test]
    fn redirect_is_followed_without_cookies() {
        let (url, server) = serve(2, |i, stream| match i {
            0 => send(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: /next\r\nSet-Cookie: id=7; Path=/\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            _ => send(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"),
        });
        let (body, result) = fetch(&url, 10, LONG);
        result.unwrap();
        assert_eq!(body, b"ok");
        let requests = server.join().unwrap();
        assert!(requests[1].starts_with("GET /next "));
        assert!(!requests[1].to_ascii_lowercase().contains("cookie"));
    }

    #[test]
    fn endless_redirects_are_given_up() {
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&seen);
        // Not joined, because it goes on waiting for requests that never come.
        let (url, _server) = serve(100, move |_, stream| {
            counter.fetch_add(1, Ordering::Relaxed);
            send(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: /file\r\nContent-Length: 0\r\n\
                 Connection: close\r\n\r\n",
            );
        });
        let (_, result) = fetch(&url, 10, LONG);
        assert!(result.is_err());
        if cfg!(windows) {
            assert!(matches!(result, Err(HttpError::Redirect)), "{result:?}");
            assert!(seen.load(Ordering::Relaxed) <= 6);
        }
    }

    #[test]
    fn address_without_a_path_asks_for_the_root() {
        let (url, server) = serve(1, |_, stream| {
            send(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let (body, result) = fetch(url.trim_end_matches("/file"), 10, LONG);
        result.unwrap();
        assert_eq!(body, b"ok");
        assert!(server.join().unwrap()[0].starts_with("GET / "));
    }

    #[test]
    fn error_page_is_not_stored() {
        let (url, server) = serve(1, |_, stream| {
            send(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\ngone",
            );
        });
        let (body, result) = fetch(&url, 100, LONG);
        assert!(matches!(result, Err(HttpError::Status(404))));
        assert!(body.is_empty());
        server.join().unwrap();
    }

    #[test]
    fn long_reply_is_cut_off() {
        let (url, server) = serve(1, |_, stream| {
            send(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            // Only ends when the other side hangs up.
            while stream.write_all(&[b'a'; 4096]).is_ok() {}
        });
        let (body, result) = fetch(&url, 100_000, LONG);
        assert!(matches!(result, Err(HttpError::TooLarge)), "{result:?}");
        assert!(body.len() <= 100_000);
        server.join().unwrap();
    }

    #[test]
    fn trickled_reply_runs_out_of_time() {
        let (url, server) = serve(1, |_, stream| {
            send(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            while stream.write_all(b"a").is_ok() {
                thread::sleep(Duration::from_millis(100));
            }
        });
        let started = Instant::now();
        let (_, result) = fetch(&url, 100_000, Duration::from_secs(2));
        assert!(matches!(result, Err(HttpError::Timeout)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        server.join().unwrap();
    }

    #[test]
    fn late_answer_runs_out_of_time() {
        let (url, server) = serve(1, |_, stream| {
            thread::sleep(Duration::from_secs(2));
            send(stream, "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        });
        let (_, result) = fetch(&url, 10, Duration::from_secs(1));
        assert!(matches!(result, Err(HttpError::Timeout)), "{result:?}");
        server.join().unwrap();
    }

    #[test]
    fn failing_writer_stops_the_request() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (url, server) = serve(1, |_, stream| {
            send(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let mut body = Body {
            out: &mut Full,
            left: 10,
        };
        let result = system::fetch(&url, LONG, &mut body);
        assert!(matches!(result, Err(HttpError::Write(_))));
        server.join().unwrap();
    }

    #[test]
    fn nobody_answering_is_an_error() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", free.local_addr().unwrap());
        drop(free);
        let (_, result) = fetch(&url, 10, LONG);
        assert!(matches!(result, Err(HttpError::Failed(_))), "{result:?}");
    }
}
