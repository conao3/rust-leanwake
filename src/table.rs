use crate::cli::Output;
use std::io::Write;

pub fn write(
    out: &mut impl Write,
    output: Output,
    header: &[&str],
    rows: &[Vec<String>],
    right_aligned: &[usize],
) -> std::io::Result<()> {
    if !matches!(output, Output::Table) {
        for row in rows {
            writeln!(out, "{}", row.join("\t"))?;
        }
        return Ok(());
    }
    let header: Vec<String> = header.iter().map(|name| (*name).to_owned()).collect();
    let lines: Vec<&Vec<String>> = std::iter::once(&header).chain(rows).collect();
    let widths: Vec<usize> = (0..header.len())
        .map(|column| {
            lines
                .iter()
                .filter_map(|line| line.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for line in lines {
        let last = line.len().saturating_sub(1);
        let cells: Vec<String> = line
            .iter()
            .enumerate()
            .map(|(column, cell)| {
                let width = widths.get(column).copied().unwrap_or(0);
                if right_aligned.contains(&column) {
                    format!("{cell:>width$}")
                } else if column == last {
                    cell.clone()
                } else {
                    format!("{cell:<width$}")
                }
            })
            .collect();
        writeln!(out, "{}", cells.join("  "))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(output: Output) -> String {
        let rows = vec![
            vec!["12".to_owned(), "Sample.lean".to_owned(), "a".to_owned()],
            vec!["3".to_owned(), "B.lean".to_owned(), "longer".to_owned()],
        ];
        let mut bytes = Vec::new();
        write(&mut bytes, output, &["Count", "Path", "Key"], &rows, &[0]).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn text_is_headerless_tab_separated_and_table_is_headed_and_aligned() {
        assert_eq!(
            render(Output::Text),
            "12\tSample.lean\ta\n3\tB.lean\tlonger\n"
        );
        assert_eq!(
            render(Output::Table),
            "Count  Path         Key\n   12  Sample.lean  a\n    3  B.lean       longer\n"
        );
    }
}
