//! Delimited-text (CSV/TSV) preview.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::atomic::Ordering;

use crate::{Cancel, Error};

/// How many records to parse between cancellation checks.
const CANCEL_EVERY: usize = 256;
/// How many fields of one record to parse between cancellation checks.
const CANCEL_EVERY_FIELDS: usize = 65_536;
/// Bytes kept of one field; the rest is parsed and dropped (a cell shows 1,000 characters).
const MAX_FIELD_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// The most fields any parsed record had, including those beyond `max_cols`.
    pub columns: usize,
    pub truncated: bool,
}

/// Field-by-field reader over csv-core, so a record with millions of fields never holds more
/// than `max_cols` of them.
struct Fields<R> {
    core: csv_core::Reader,
    src: R,
    /// Bytes consumed by the parser.
    pos: u64,
    eof: bool,
}

impl<R: BufRead> Fields<R> {
    /// The next record's first `max_cols` fields into `out`; returns its total field count,
    /// or `None` at the end of the input.
    fn record(
        &mut self,
        max_cols: usize,
        out: &mut Vec<String>,
        cancel: &Cancel,
    ) -> Result<Option<usize>, Error> {
        out.clear();
        let mut field = Vec::new();
        let mut n = 0usize;
        let mut chunk = [0u8; 4096];
        loop {
            let Self { core, src, .. } = self;
            let input = if self.eof { &[][..] } else { src.fill_buf()? };
            let at_eof = input.is_empty();
            let (res, nin, nout) = core.read_field(input, &mut chunk);
            src.consume(nin);
            self.pos += nin as u64;
            self.eof |= at_eof;
            if n < max_cols && field.len() < MAX_FIELD_BYTES {
                let k = nout.min(MAX_FIELD_BYTES - field.len());
                field.extend_from_slice(&chunk[..k]);
            }
            match res {
                csv_core::ReadFieldResult::InputEmpty | csv_core::ReadFieldResult::OutputFull => {}
                csv_core::ReadFieldResult::Field { record_end } => {
                    if n < max_cols {
                        out.push(String::from_utf8_lossy(&field).into_owned());
                    }
                    field.clear();
                    n += 1;
                    if n.is_multiple_of(CANCEL_EVERY_FIELDS) && cancel.load(Ordering::Relaxed) {
                        return Err(Error::Cancelled);
                    }
                    if record_end {
                        return Ok(Some(n));
                    }
                }
                csv_core::ReadFieldResult::End => return Ok(None),
            }
        }
    }
}

/// Read the first record as the header and up to `max_rows` data rows of at most `max_cols`
/// fields each (`columns` reports the widest record). Rows may have differing lengths; invalid
/// UTF-8 is replaced. `truncated` is set when more rows exist.
///
/// At most `max_bytes` of the file are read, so one enormous or unterminated record cannot be
/// loaded whole. When the budget cuts a data row, that row is dropped and `truncated` is set;
/// when it cuts the header, the result is `Err(TooLarge)`. (A record ending exactly at the budget
/// counts as cut.)
pub fn csv_preview(
    path: &Path,
    delim: u8,
    max_rows: usize,
    max_cols: usize,
    max_bytes: usize,
    cancel: &Cancel,
) -> Result<Table, Error> {
    let file = File::open(path)?;
    let budget = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let over_budget = file.metadata()?.len() > budget;
    let mut rdr = Fields {
        core: csv_core::ReaderBuilder::new().delimiter(delim).build(),
        src: BufReader::new(file.take(budget)),
        pos: 0,
        eof: false,
    };
    // The last record read may have been cut short by the budget.
    let cut = |rdr: &Fields<_>| over_budget && rdr.pos >= budget;
    let mut rec = Vec::new();
    let mut table = Table {
        header: Vec::new(),
        rows: Vec::new(),
        columns: 0,
        truncated: false,
    };
    let Some(n) = rdr.record(max_cols, &mut rec, cancel)? else {
        return Ok(table);
    };
    if cut(&rdr) {
        return Err(Error::TooLarge);
    }
    table.header = std::mem::take(&mut rec);
    table.columns = n;
    let mut count = 0usize;
    while let Some(n) = rdr.record(max_cols, &mut rec, cancel)? {
        if table.rows.len() >= max_rows || cut(&rdr) {
            table.truncated = true;
            break;
        }
        count += 1;
        if count.is_multiple_of(CANCEL_EVERY) && cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        table.columns = table.columns.max(n);
        table.rows.push(std::mem::take(&mut rec));
    }
    Ok(table)
}
