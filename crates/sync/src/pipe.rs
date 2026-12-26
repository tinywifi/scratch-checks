use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Read, Write},
    sync::{Arc, Condvar, Mutex},
    thread,
};

#[derive(Default)]
struct Line {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    incoming: [VecDeque<u8>; 2],
    waiting: [bool; 2],
    closed: bool,
}

/// One end of an in-memory connection. It can change, cut and record what it writes.
/// A read times out as soon as both ends wait for each other.
pub struct End {
    line: Arc<Line>,
    side: usize,
    sent: Arc<Mutex<Vec<u8>>>,
    pub flip: Option<usize>,
    pub cut: Option<usize>,
}

impl End {
    pub fn sent(&self) -> Arc<Mutex<Vec<u8>>> {
        self.sent.clone()
    }
}

pub fn pipe() -> (End, End) {
    let line = Arc::new(Line::default());
    let end = |side| End {
        line: line.clone(),
        side,
        sent: Arc::default(),
        flip: None,
        cut: None,
    };
    (end(0), end(1))
}

pub fn both<A: Send, B>(
    ends: (End, End),
    a: impl FnOnce(End) -> A + Send,
    b: impl FnOnce(End) -> B,
) -> (A, B) {
    thread::scope(|scope| {
        let a = scope.spawn(|| a(ends.0));
        let b = b(ends.1);
        (a.join().unwrap(), b)
    })
}

impl Read for End {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (me, other) = (self.side, 1 - self.side);
        let mut state = self.line.state.lock().unwrap();
        while state.incoming[me].is_empty() && !state.closed {
            if state.waiting[other] && state.incoming[other].is_empty() {
                return Err(ErrorKind::TimedOut.into());
            }
            state.waiting[me] = true;
            state = self.line.changed.wait(state).unwrap();
            state.waiting[me] = false;
        }
        state.incoming[me].read(buf)
    }
}

impl Write for End {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut sent = self.sent.lock().unwrap();
        let mut state = self.line.state.lock().unwrap();
        for byte in buf {
            state.closed |= self.cut == Some(sent.len());
            if state.closed {
                self.line.changed.notify_all();
                return Err(ErrorKind::BrokenPipe.into());
            }
            let changed = u8::from(self.flip == Some(sent.len()));
            sent.push(*byte);
            state.incoming[1 - self.side].push_back(byte ^ changed);
        }
        self.line.changed.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for End {
    fn drop(&mut self) {
        if let Ok(mut state) = self.line.state.lock() {
            state.closed = true;
        }
        self.line.changed.notify_all();
    }
}

/// A stream whose timeout has run out, as Unix reports it.
pub struct Silent;

impl Read for Silent {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(ErrorKind::WouldBlock.into())
    }
}

impl Write for Silent {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
