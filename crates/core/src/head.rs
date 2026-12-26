use crate::search::read_head;
use crate::{ClipId, Error, Kind, Store};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// The first `most` bytes of what stands for a clip of this kind: its text, its list of files or
    /// its image. `None` if there is none. However long the clip is, no more of it is read.
    pub fn head(&self, id: ClipId, kind: Kind, most: usize) -> Result<Option<Vec<u8>>, Error> {
        let name = match kind {
            Kind::Text => "text/plain",
            Kind::Files => "text/uri-list",
            Kind::Image => "image/png",
            Kind::Other => return Ok(None),
        };
        // SQLite knows the length of a blob without reading it.
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, CASE WHEN length(data) <= ?3 THEN data END FROM formats
             WHERE clip_id = ?1 AND name = ?2 AND original = 0",
        )?;
        let short = i64::try_from(most).unwrap_or(i64::MAX);
        let found = stmt
            .query_row(params![id.0, name, short], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((format, data)): Option<(i64, Option<Vec<u8>>)> = found else {
            return Ok(None);
        };
        if data.is_some() {
            return Ok(data);
        }
        let mut head = Vec::new();
        read_head(&self.conn, &mut None, format, most, &mut head)?;
        Ok(Some(head))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Added, Capture, Format, Origin};

    #[test]
    fn a_head_is_the_start_of_what_stands_for_the_clip() {
        let mut store = Store::in_memory().unwrap();
        let mut add = |formats: &[(&str, &str)]| {
            let clip = Capture {
                formats: formats
                    .iter()
                    .map(|(name, data)| Format {
                        name: name.to_string(),
                        data: data.as_bytes().to_vec(),
                    })
                    .collect(),
                source_app: None,
                at: 1,
                origin: Origin::default(),
            };
            let Ok(Added::New(id)) = store.add(&clip) else {
                panic!("not added");
            };
            id
        };
        let text = add(&[("text/html", "<b>no</b>"), ("text/plain", "one\ntwo")]);
        let files = add(&[("text/uri-list", "file:///a")]);
        let other = add(&[("win:Odd", "x")]);
        let head = |id, kind, most| {
            let head = store.head(id, kind, most).unwrap();
            head.map(|head| String::from_utf8(head).unwrap())
        };
        assert_eq!(head(text, Kind::Text, 100).as_deref(), Some("one\ntwo"));
        assert_eq!(head(text, Kind::Text, 7).as_deref(), Some("one\ntwo"));
        assert_eq!(head(text, Kind::Text, 4).as_deref(), Some("one\n"));
        assert_eq!(head(files, Kind::Files, 100).as_deref(), Some("file:///a"));
        assert_eq!(head(text, Kind::Image, 100), None);
        assert_eq!(head(other, Kind::Other, 100), None);
        assert_eq!(head(ClipId(99), Kind::Text, 100), None);
    }
}
