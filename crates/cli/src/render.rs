//! Text rendering of results and engine snapshots.

use std::io::{self, Write};

use glassdb_engine::{
    DbStateSnapshot, PageHexInspection, PageSource, QueryResult, RecoveryReport, SqlValue,
};

/// Keys shown per node before the middle is elided.
const KEYS_SHOWN: usize = 16;

/// Keeps a cell on one line and terminal escapes inert.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn cell(value: &SqlValue) -> String {
    match value {
        SqlValue::Int(value) => value.to_string(),
        SqlValue::Text(value) => printable(value),
        SqlValue::Bool(true) => "TRUE".to_owned(),
        SqlValue::Bool(false) => "FALSE".to_owned(),
    }
}

/// An aligned ASCII table.
pub fn table<H: AsRef<str>>(
    out: &mut impl Write,
    headers: &[H],
    rows: &[Vec<String>],
) -> io::Result<()> {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(column, header)| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .fold(header.as_ref().chars().count(), usize::max)
        })
        .collect();
    let border: String = widths
        .iter()
        .map(|width| format!("+{}", "-".repeat(width + 2)))
        .collect();
    let line = |out: &mut dyn Write, cells: &mut dyn Iterator<Item = &str>| {
        for (cell, width) in cells.zip(&widths) {
            write!(out, "| {cell:<width$} ")?;
        }
        writeln!(out, "|")
    };
    writeln!(out, "{border}+")?;
    line(out, &mut headers.iter().map(AsRef::as_ref))?;
    writeln!(out, "{border}+")?;
    for row in rows {
        line(out, &mut row.iter().map(String::as_str))?;
    }
    writeln!(out, "{border}+")
}

/// A statement result: a table for `SELECT` and `EXPLAIN`, else its message.
pub fn result(out: &mut impl Write, result: &QueryResult) -> io::Result<()> {
    if result.columns.is_empty() {
        return writeln!(out, "{}", result.message);
    }
    let rows: Vec<Vec<String>> = result
        .rows
        .iter()
        .map(|row| row.iter().map(cell).collect())
        .collect();
    table(out, &result.columns, &rows)?;
    writeln!(out, "({} row(s))", result.rows.len())
}

fn keys(keys: &[i64]) -> String {
    let join = |keys: &[i64]| {
        keys.iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    match keys.last() {
        Some(last) if keys.len() > KEYS_SHOWN => format!(
            "[{}, ..., {last}] ({} keys)",
            join(&keys[..KEYS_SHOWN - 1]),
            keys.len()
        ),
        _ => format!("[{}]", join(keys)),
    }
}

pub fn tree(out: &mut impl Write, state: &DbStateSnapshot) -> io::Result<()> {
    let tree = &state.tree;
    if state.crashed {
        writeln!(out, "crashed: showing the tree stored on disk")?;
    }
    if tree.nodes.is_empty() {
        return writeln!(out, "B+Tree is empty");
    }
    writeln!(
        out,
        "B+Tree: depth {}, {} node(s), {} leaf(s), root page {}",
        tree.depth, tree.node_count, tree.leaf_count, tree.root_page_id
    )?;
    let mut level = None;
    for node in &tree.nodes {
        if level != Some(node.level) {
            level = Some(node.level);
            writeln!(out, "level {}:", node.level)?;
        }
        let indent = "  ".repeat(node.level + 1);
        write!(
            out,
            "{indent}page {} {} keys={}",
            node.page_id,
            node.node_type,
            keys(&node.keys)
        )?;
        if node.children.is_empty() {
            match node.next_leaf_page_id {
                0 => writeln!(out, " next_leaf=none")?,
                next => writeln!(out, " next_leaf={next}")?,
            }
        } else {
            let children: Vec<i64> = node.children.iter().map(|&id| i64::from(id)).collect();
            writeln!(out, " children={}", self::keys(&children))?;
        }
    }
    Ok(())
}

fn yes_no(flag: bool) -> String {
    if flag { "yes" } else { "no" }.to_owned()
}

pub fn pages(out: &mut impl Write, state: &DbStateSnapshot) -> io::Result<()> {
    let rows: Vec<Vec<String>> = state
        .disk
        .pages
        .iter()
        .map(|page| {
            vec![
                page.page_id.to_string(),
                page.disk_page_type.clone(),
                page.ram_page_type.clone(),
                yes_no(page.in_ram),
                yes_no(page.dirty),
                yes_no(page.out_of_sync),
            ]
        })
        .collect();
    let headers = ["page", "disk", "ram", "in_ram", "dirty", "out_of_sync"];
    table(out, &headers, &rows)?;
    let pool = &state.buffer_pool;
    writeln!(
        out,
        "stored pages: {}, allocated: {}, freelist head: {}",
        state.disk.page_count, state.header.page_count, state.header.freelist_head
    )?;
    writeln!(
        out,
        "buffer pool: {}/{} frames, {} hits, {} misses, {} evictions (since open)",
        pool.frames.len(),
        pool.capacity,
        pool.hits,
        pool.misses,
        pool.evictions
    )?;
    let lru: Vec<String> = pool
        .frames
        .iter()
        .map(|f| format!("{}{}", f.page_id, if f.dirty { "*" } else { "" }))
        .collect();
    writeln!(
        out,
        "LRU order, oldest first (* = dirty): {}",
        lru.join(" ")
    )
}

pub fn wal(out: &mut impl Write, state: &DbStateSnapshot) -> io::Result<()> {
    let wal = &state.wal;
    let rows: Vec<Vec<String>> = wal
        .entries
        .iter()
        .map(|entry| {
            let status = if !entry.crc_valid {
                "CORRUPT"
            } else if entry.checkpointed {
                "CHECKPOINTED"
            } else if entry.synced {
                "SYNCED"
            } else {
                "UNSYNCED"
            };
            vec![
                entry.lsn.to_string(),
                entry.tx_id.to_string(),
                entry.record_type.name().to_owned(),
                entry.page_id.to_string(),
                entry.payload_len.to_string(),
                format!("{:08x}", entry.crc32),
                status.to_owned(),
            ]
        })
        .collect();
    let headers = [
        "LSN", "tx_id", "type", "page_id", "bytes", "CRC32", "status",
    ];
    table(out, &headers, &rows)?;
    writeln!(
        out,
        "log: {} bytes, next LSN {}, synced up to {}, last checkpoint {}{}",
        wal.size_bytes,
        wal.next_lsn,
        wal.last_synced_lsn,
        wal.last_checkpoint_lsn,
        if wal.corrupt_tail {
            ", DAMAGED TAIL"
        } else {
            ""
        }
    )?;
    writeln!(out, "only the most recent frames are kept for inspection")
}

pub fn hex(out: &mut impl Write, page: &PageHexInspection) -> io::Result<()> {
    let source = match page.source {
        PageSource::Ram => "ram",
        PageSource::Disk => "disk",
    };
    writeln!(
        out,
        "page {} ({source}): {}, out_of_sync: {}",
        page.page_id,
        page.page_type,
        yes_no(page.out_of_sync)
    )?;
    if page.page_type == "UNALLOCATED" && page.source == PageSource::Ram {
        writeln!(
            out,
            "the page is not in RAM; try '.hex {} disk'",
            page.page_id
        )?;
    }
    for region in &page.regions {
        writeln!(
            out,
            "  [{:>4}..{:>4}] {}: {}",
            region.start, region.end, region.label, region.description
        )?;
    }
    for (line, chunk) in page.bytes.chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|byte| format!("{byte:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|&byte| {
                if byte == b' ' || byte.is_ascii_graphic() {
                    char::from(byte)
                } else {
                    '.'
                }
            })
            .collect();
        writeln!(out, "{:04x}  {:<47}  |{ascii}|", line * 16, hex.join(" "))?;
    }
    Ok(())
}

fn ids<T: ToString>(ids: &[T]) -> String {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    format!("[{}]", ids.join(", "))
}

pub fn recovery(out: &mut impl Write, report: &RecoveryReport) -> io::Result<()> {
    writeln!(out, "recovery complete")?;
    writeln!(out, "  replayed_txs:    {}", ids(&report.replayed_txs))?;
    writeln!(out, "  replayed_pages:  {}", report.replayed_pages)?;
    writeln!(out, "  discarded_txs:   {}", ids(&report.discarded_txs))?;
    writeln!(out, "  truncated_bytes: {}", report.truncated_bytes)
}

/// The pages a crash lost.
pub fn crash(out: &mut impl Write, lost: &[u32]) -> io::Result<()> {
    writeln!(
        out,
        "crash simulated: dirty pages lost from RAM: {}",
        ids(lost)
    )?;
    writeln!(out, "run .recover to replay the write-ahead log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_align_by_characters_and_escape_controls() {
        let mut out = Vec::new();
        let rows = vec![vec![cell(&SqlValue::Text("ação\n".to_owned()))]];
        table(&mut out, &["v"], &rows).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "+--------+\n| v      |\n+--------+\n| ação\\n |\n+--------+\n"
        );
    }

    #[test]
    fn long_key_lists_are_elided() {
        assert_eq!(keys(&[1, 2]), "[1, 2]");
        let many: Vec<i64> = (1..=40).collect();
        assert!(keys(&many).ends_with("15, ..., 40] (40 keys)"));
    }
}
