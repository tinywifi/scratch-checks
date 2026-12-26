use crate::expire::UNPROTECTED;
use crate::store::{Error, ROW_COLUMNS, Row, Store, kind_from, path_of, row_from, with_ending};
use crate::{ClipId, Kind, Limits};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// What the history takes, for the person who wants to know or to limit it.
///
/// The data of the clips is what the limit on the size counts. The file is larger:
/// it also has what the list shows of each clip, the index for the search and the
/// copy buffers, and until `compact` has run, the room that deleted clips had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// None for a history in memory.
    pub path: Option<PathBuf>,
    /// The file together with its log.
    pub file_bytes: u64,
    /// Those in the list. A clip that waits for an undo is not one of them.
    pub clips: u64,
    /// How many clips of a kind there are, and the bytes of their data. Only for
    /// the kinds that there are.
    pub by_kind: Vec<(Kind, u64, u64)>,
    /// What `max_total_bytes` is held against: the data of the clips that a limit
    /// may remove. The rest of the bytes in `by_kind` belongs to clips that are
    /// kept, pinned, in a group or have a hotkey.
    pub limited_bytes: u64,
    /// How many clips `expire` would remove, as from [`Store::over_limits`].
    pub over_limit: u64,
}

/// One format of a clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatSize {
    pub name: String,
    pub bytes: u64,
    /// Belongs to the clip as it was copied, before its text was cleaned.
    pub original: bool,
}

impl Store {
    /// Reads every clip in the list, so ask on the thread of the store.
    pub fn usage(&self, limits: &Limits, now: i64) -> Result<Usage, Error> {
        let path = path_of(&self.conn);
        let mut usage = Usage {
            path: path.map(Path::to_path_buf),
            file_bytes: path.map_or(Ok(0), bytes_on_disk)?,
            clips: 0,
            by_kind: Vec::new(),
            limited_bytes: 0,
            over_limit: self.over_limits(limits, now)?,
        };
        // Counted here, because GROUP BY would sort all the clips first.
        let mut kinds = [(0, 0); 4];
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT kind, size, {UNPROTECTED} FROM clips WHERE deleted_at IS NULL"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let size = r.get::<_, i64>(1)?.max(0) as u64;
            let (clips, bytes) = &mut kinds[kind_from(r.get(0)?) as usize];
            *clips += 1;
            *bytes += size;
            if r.get(2)? {
                usage.limited_bytes += size;
            }
        }
        for (kind, (clips, bytes)) in (0..).map(kind_from).zip(kinds) {
            usage.clips += clips;
            if clips > 0 {
                usage.by_kind.push((kind, clips, bytes));
            }
        }
        Ok(usage)
    }

    /// The clips with the most data, the largest first, also those that no limit
    /// removes.
    pub fn largest(&self, n: u32) -> Result<Vec<Row>, Error> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ROW_COLUMNS} FROM clips c WHERE c.deleted_at IS NULL
             ORDER BY c.size DESC, c.seq DESC LIMIT ?1"
        ))?;
        let rows = stmt.query_map([n], row_from)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The formats of a clip in the order in which they were copied, and then
    /// those from before it was cleaned. The data itself is not read.
    pub fn format_sizes(&self, id: ClipId) -> Result<Vec<FormatSize>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT f.name, length(f.data), f.original
             FROM clips c JOIN formats f ON f.clip_id = c.id
             WHERE c.id = ?1 AND c.deleted_at IS NULL ORDER BY f.original, f.id",
        )?;
        let sizes = stmt.query_map([id.0], |r| {
            Ok(FormatSize {
                name: r.get(0)?,
                bytes: r.get::<_, i64>(1)? as u64,
                original: r.get(2)?,
            })
        })?;
        Ok(sizes.collect::<Result<_, _>>()?)
    }
}

// Asks for the lengths only. While a store is open, nothing else may open the
// file, see `Store::open`.
fn bytes_on_disk(history: &Path) -> std::io::Result<u64> {
    let file = std::fs::metadata(history)?.len();
    match std::fs::metadata(with_ending(history, "-wal")) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(file),
        log => Ok(file + log?.len()),
    }
}
