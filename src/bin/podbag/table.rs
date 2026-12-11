//! The CLI tables, shared by `podbag image` and `podbag container`. Wide
//! characters such as 한글 or 日本語 take two terminal columns, so cells are
//! measured and padded by their displayed width, not their byte or character
//! count. The widths come from one pass over the header and every row; each
//! line is then formatted and written as it goes, so a long listing keeps no
//! padded rows in memory.

use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

/// Write `header` and `rows` as a table, with `separator` between the cells.
pub(crate) fn write_table<W: Write, const N: usize>(
    out: &mut W,
    header: &[&str; N],
    rows: &[[String; N]],
    separator: &str,
) -> io::Result<()> {
    let widths = widths(header, rows);
    write_line(out, header.iter().copied(), &widths, separator)?;
    for row in rows {
        write_line(out, row.iter().map(String::as_str), &widths, separator)?;
    }
    Ok(())
}

/// Each column's width: the widest of its header and cells, in display columns.
fn widths<const N: usize>(header: &[&str; N], rows: &[[String; N]]) -> [usize; N] {
    let mut widths: [usize; N] = std::array::from_fn(|i| header[i].width());
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    widths
}

/// One line: every cell padded to its column's width, the padding at the end of
/// the line dropped.
fn write_line<'a, W: Write, I: Iterator<Item = &'a str>>(
    out: &mut W,
    cells: I,
    widths: &[usize],
    separator: &str,
) -> io::Result<()> {
    let mut line = String::new();
    for (i, (cell, width)) in cells.zip(widths).enumerate() {
        if i > 0 {
            line.push_str(separator);
        }
        line.push_str(cell);
        for _ in 0..width.saturating_sub(cell.width()) {
            line.push(' ');
        }
    }
    writeln!(out, "{}", line.trim_end())
}

/// Print the table on stdout, a row at a time. A broken pipe ends the
/// listing quietly; any other write failure is returned to the caller.
pub(crate) fn print_table<const N: usize>(
    header: &[&str; N],
    rows: &[[String; N]],
    separator: &str,
) -> io::Result<()> {
    let stdout = io::stdout();
    match write_table(&mut stdout.lock(), header, rows, separator) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines `write_table` writes, as strings.
    fn lines<const N: usize>(
        header: &[&str; N],
        rows: &[[String; N]],
        separator: &str,
    ) -> Vec<String> {
        let mut out = Vec::new();
        write_table(&mut out, header, rows, separator).expect("writing to a Vec cannot fail");
        String::from_utf8(out)
            .expect("the table is UTF-8")
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The column where the given cell starts, in terminal display columns.
    fn column(line: &str, cell: &str) -> usize {
        let at = line.find(cell).expect("cell present in the line");
        line[..at].width()
    }

    #[test]
    fn starts_star_counts_in_the_same_display_column() {
        let header = ["NAME", "DESCRIPTION", "STARS", "OFFICIAL"];
        let rows = [
            [
                "busybox".to_string(),
                "A small and portable image".to_string(),
                "2000".to_string(),
                "[OK]".to_string(),
            ],
            [
                "hangugeo".to_string(),
                "한글 설명".to_string(),
                "42".to_string(),
                String::new(),
            ],
        ];
        let lines = lines(&header, &rows, "  ");
        let stars = column(&lines[0], "STARS");
        assert_eq!(column(&lines[1], "2000"), stars);
        assert_eq!(column(&lines[2], "42"), stars);
        // The empty last cell leaves no padding at the end of the line.
        assert!(
            !lines[2].ends_with(' '),
            "no trailing padding: {:?}",
            lines[2]
        );
    }

    #[test]
    fn pads_a_wide_cell_to_its_display_width() {
        let header = ["DESCRIPTION", "STARS"];
        let rows = [["한글".to_string(), "42".to_string()]];
        // 한글 fills two columns per character: the cell pads to the header's
        // width (11), not to its 2 characters or its 6 bytes.
        assert_eq!(lines(&header, &rows, "  ")[1], "한글         42");
    }

    #[test]
    fn keeps_ascii_rows_aligned_with_the_header() {
        let header = ["NAME", "STARS"];
        let rows = [
            ["busybox".to_string(), "2000".to_string()],
            ["alpine".to_string(), "9000".to_string()],
        ];
        assert_eq!(
            lines(&header, &rows, "  "),
            vec!["NAME     STARS", "busybox  2000", "alpine   9000"]
        );
    }

    #[test]
    fn a_container_table_separates_its_cells_with_three_spaces() {
        let header = ["NAME", "IMAGE", "STATUS"];
        let rows = [
            [
                "web".to_string(),
                "busybox:latest".to_string(),
                "Up 2 minutes".to_string(),
            ],
            [
                "日本語".to_string(),
                "alpine:3".to_string(),
                "Exited (0)".to_string(),
            ],
        ];
        let lines = lines(&header, &rows, "   ");
        assert_eq!(lines[1], "web      busybox:latest   Up 2 minutes");
        // 日本語 fills six columns; every later column starts at the same
        // display offset as the header.
        assert_eq!(column(&lines[0], "STATUS"), column(&lines[2], "Exited"));
        assert_eq!(column(&lines[0], "IMAGE"), column(&lines[2], "alpine"));
        assert_eq!(column(&lines[0], "IMAGE"), column(&lines[1], "busybox"));
    }
}
