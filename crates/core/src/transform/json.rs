use super::{TransformError, position_of};

const MAX_JSON_DEPTH: usize = 128;
const MAX_INDENTED: usize = 64 << 20;

struct JsonWriter<'a> {
    text: &'a str,
    pos: usize,
    out: String,
    pretty: bool,
    refused: Option<TransformError>,
}

// The error is the byte offset where parsing gave up.
type Parsed = Result<(), usize>;

pub(super) fn reformat_json(text: &str, pretty: bool) -> Result<String, TransformError> {
    let mut writer = JsonWriter {
        text,
        pos: 0,
        out: String::with_capacity(text.len()),
        pretty,
        refused: None,
    };
    match writer.document() {
        Ok(()) => Ok(writer.out),
        Err(at) => Err(writer.refused.unwrap_or_else(|| {
            let (line, column) = position_of(text, at);
            TransformError::InvalidJson { line, column }
        })),
    }
}

impl JsonWriter<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    // Indents can make the result more than a hundred times as long as the text.
    fn check_room(&mut self, needed: usize) -> Parsed {
        if self.pretty && self.out.len() + needed > MAX_INDENTED {
            self.refused = Some(TransformError::TooLarge {
                limit: MAX_INDENTED,
            });
            return Err(self.pos);
        }
        Ok(())
    }

    fn line_break(&mut self, depth: usize) -> Parsed {
        if self.pretty {
            self.check_room(1 + depth * 2)?;
            self.out.push('\n');
            self.out.push_str(&" ".repeat(depth * 2));
        }
        Ok(())
    }

    fn document(&mut self) -> Parsed {
        self.skip_space();
        self.value(0)?;
        self.skip_space();
        if self.pos < self.text.len() {
            return Err(self.pos);
        }
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Parsed {
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string(),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') => self.literal("true"),
            Some(b'f') => self.literal("false"),
            Some(b'n') => self.literal("null"),
            _ => Err(self.pos),
        }
    }

    fn open(&mut self, depth: usize, bracket: char, close: u8) -> Result<bool, usize> {
        if depth >= MAX_JSON_DEPTH {
            self.refused = Some(TransformError::JsonTooDeep {
                limit: MAX_JSON_DEPTH,
            });
            return Err(self.pos);
        }
        self.pos += 1;
        self.out.push(bracket);
        self.skip_space();
        if self.peek() == Some(close) {
            self.pos += 1;
            self.out.push(char::from(close));
            return Ok(false);
        }
        Ok(true)
    }

    fn separator_or_close(&mut self, depth: usize, close: u8) -> Result<bool, usize> {
        self.skip_space();
        match self.peek() {
            Some(b',') => {
                self.pos += 1;
                self.out.push(',');
                self.skip_space();
                Ok(true)
            }
            Some(c) if c == close => {
                self.pos += 1;
                self.line_break(depth)?;
                self.out.push(char::from(close));
                Ok(false)
            }
            _ => Err(self.pos),
        }
    }

    fn object(&mut self, depth: usize) -> Parsed {
        if !self.open(depth, '{', b'}')? {
            return Ok(());
        }
        loop {
            self.line_break(depth + 1)?;
            if self.peek() != Some(b'"') {
                return Err(self.pos);
            }
            self.string()?;
            self.skip_space();
            if self.peek() != Some(b':') {
                return Err(self.pos);
            }
            self.pos += 1;
            self.out.push(':');
            if self.pretty {
                self.out.push(' ');
            }
            self.skip_space();
            self.value(depth + 1)?;
            if !self.separator_or_close(depth, b'}')? {
                return Ok(());
            }
        }
    }

    fn array(&mut self, depth: usize) -> Parsed {
        if !self.open(depth, '[', b']')? {
            return Ok(());
        }
        loop {
            self.line_break(depth + 1)?;
            self.value(depth + 1)?;
            if !self.separator_or_close(depth, b']')? {
                return Ok(());
            }
        }
    }

    fn copy_from(&mut self, start: usize) -> Parsed {
        match self.text.get(start..self.pos) {
            Some(raw) => {
                self.check_room(raw.len())?;
                self.out.push_str(raw);
                Ok(())
            }
            None => Err(start),
        }
    }

    fn string(&mut self) -> Parsed {
        let start = self.pos;
        self.pos += 1;
        loop {
            match self.peek() {
                None => return Err(self.pos),
                Some(b'"') => {
                    self.pos += 1;
                    return self.copy_from(start);
                }
                Some(b'\\') => self.escape()?,
                Some(c) if c < 0x20 => return Err(self.pos),
                Some(_) => self.pos += 1,
            }
        }
    }

    fn escape(&mut self) -> Parsed {
        match self.text.as_bytes().get(self.pos + 1) {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                self.pos += 2;
                Ok(())
            }
            Some(b'u') => {
                let digits = self.text.as_bytes().get(self.pos + 2..self.pos + 6);
                match digits {
                    Some(d) if d.iter().all(u8::is_ascii_hexdigit) => {
                        self.pos += 6;
                        Ok(())
                    }
                    _ => Err(self.pos),
                }
            }
            _ => Err(self.pos),
        }
    }

    fn digits(&mut self) -> Parsed {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            Err(self.pos)
        } else {
            Ok(())
        }
    }

    fn number(&mut self) -> Parsed {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => self.digits()?,
            _ => return Err(self.pos),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits()?;
        }
        self.copy_from(start)
    }

    fn literal(&mut self, word: &str) -> Parsed {
        let rest = self.text.get(self.pos..).unwrap_or("");
        if !rest.starts_with(word) {
            return Err(self.pos);
        }
        self.pos += word.len();
        self.out.push_str(word);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::run;
    use super::super::{Transform, TransformError};

    #[test]
    fn pretty_json_keeps_order_and_numbers() {
        let compact = r#"{"b":1,"a":[1.0,12345678901234567890,{}],"s":"x\u00e9","e":[]}"#;
        let pretty = "{\n  \"b\": 1,\n  \"a\": [\n    1.0,\n    12345678901234567890,\n    {}\n  ],\n  \"s\": \"x\\u00e9\",\n  \"e\": []\n}";
        assert_eq!(run(Transform::PrettyJson, compact), pretty);
        assert_eq!(run(Transform::MinifyJson, pretty), compact);
    }

    #[test]
    fn json_escapes_and_duplicate_keys_survive() {
        let src = r#"{"a":"x\/y\"z","a":2}"#;
        assert_eq!(run(Transform::MinifyJson, src), src);
        assert_eq!(
            run(Transform::PrettyJson, src),
            "{\n  \"a\": \"x\\/y\\\"z\",\n  \"a\": 2\n}"
        );
    }

    #[test]
    fn bad_json_is_an_error() {
        for bad in [
            "",
            "{\"a\":}",
            "[1,]",
            "{\"a\":1} x",
            "01",
            "[1",
            "{'a':1}",
            "\"a\nb\"",
        ] {
            assert!(Transform::PrettyJson.apply(bad).is_err(), "{bad:?}");
            assert!(Transform::MinifyJson.apply(bad).is_err(), "{bad:?}");
        }
        let deep = "[".repeat(100_000);
        assert!(Transform::MinifyJson.apply(&deep).is_err());
    }

    #[test]
    fn json_error_reports_position() {
        let err = Transform::PrettyJson.apply("{\n  \"a\": }").unwrap_err();
        assert_eq!(err, TransformError::InvalidJson { line: 2, column: 8 });
    }

    #[test]
    fn json_that_is_too_deep_is_not_called_invalid() {
        let nested = |depth| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(run(Transform::MinifyJson, &nested(128)), nested(128));
        assert_eq!(
            Transform::PrettyJson.apply(&nested(129)).unwrap_err(),
            TransformError::JsonTooDeep { limit: 128 }
        );
    }

    #[test]
    fn a_result_that_indents_make_too_large_is_refused() {
        let nested = format!("{}{}", "[".repeat(127), "]".repeat(127));
        let list = |len: usize| format!("[{}0]", format!("{nested},").repeat(len / nested.len()));
        assert!(Transform::PrettyJson.apply(&list(64 * 1024)).is_ok());
        let long = list(1024 * 1024);
        assert_eq!(
            Transform::PrettyJson.apply(&long).unwrap_err(),
            TransformError::TooLarge { limit: 64 << 20 }
        );
        assert_eq!(run(Transform::MinifyJson, &long), long);
    }
}
