//! Reading a markdown board file: front matter, `## ` columns and list-item cards.
//!
//! A file is handled as its lines, each with its own line ending, so a write can change some
//! lines and give every other byte back unchanged.

/// The file's lines, each keeping its ending (`\n` or `\r\n`; the last may have none).
pub fn lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

/// A line without its ending.
pub fn bare(line: &str) -> &str {
    line.trim_end_matches(['\n', '\r'])
}

/// The ending this file uses, for lines a write adds.
pub fn ending(lines: &[String]) -> &'static str {
    if lines.iter().any(|l| l.ends_with("\r\n")) {
        "\r\n"
    } else {
        "\n"
    }
}

/// Front matter: the `---` block at the very top.
#[derive(Debug, Default)]
pub struct FrontMatter {
    /// Top-level `key: value` pairs, with the line index of each and its value unquoted.
    pub fields: Vec<(String, usize, String)>,
    /// The index of the closing `---`, when there is front matter.
    pub close: Option<usize>,
}

impl FrontMatter {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, _, v)| v.as_str())
    }

    pub fn line_of(&self, key: &str) -> Option<usize> {
        self.fields
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, i, _)| *i)
    }

    /// The first line after the front matter.
    pub fn body_start(&self) -> usize {
        self.close.map_or(0, |c| c + 1)
    }
}

pub fn front_matter(lines: &[String]) -> FrontMatter {
    let mut fm = FrontMatter::default();
    if lines.first().map(|l| bare(l).trim_end()) != Some("---") {
        return fm;
    }
    for (i, line) in lines.iter().enumerate().skip(1) {
        let text = bare(line);
        if text.trim_end() == "---" || text.trim_end() == "..." {
            fm.close = Some(i);
            return fm;
        }
        if text.starts_with([' ', '\t', '-', '#']) {
            continue;
        }
        if let Some((key, value)) = text.split_once(':') {
            fm.fields
                .push((key.trim().to_string(), i, unquote(value.trim())));
        }
    }
    // No closing line: not front matter.
    FrontMatter::default()
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        let inner = &v[1..v.len() - 1];
        if v.starts_with('\'') {
            return inner.replace("''", "'");
        }
        // The escapes yaml_scalar writes, and the common ones besides.
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        out
    } else {
        v.to_string()
    }
}

/// A value as a YAML scalar: plain when that reads back the same, quoted otherwise.
pub fn yaml_scalar(value: &str) -> String {
    let plain = !value.is_empty()
        && !value.starts_with([
            ' ', '-', '?', ':', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`',
        ])
        && !value.ends_with(' ')
        && !value.contains(": ")
        && !value.contains(" #")
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "yes" | "no" | "~"
        )
        && value.parse::<f64>().is_err();
    if plain {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// A list item's parts: whether it has a checkbox, whether that is ticked, and its text.
pub fn list_item(line: &str) -> Option<(bool, bool, &str)> {
    let text = bare(line);
    let rest = text
        .strip_prefix("- ")
        .or_else(|| text.strip_prefix("* "))
        .or_else(|| text.strip_prefix("+ "))
        .or(if matches!(text, "-" | "*" | "+") {
            Some("")
        } else {
            None
        })?;
    for (mark, done) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
        if let Some(after) = rest.strip_prefix(mark) {
            if after.is_empty() || after.starts_with(' ') {
                return Some((true, done, after.trim_start()));
            }
        }
    }
    Some((false, false, rest))
}

/// A fence line's marker and length (three or more backticks or tildes, at most three spaces
/// in), and whether anything but spaces follows it (an info string only an opening fence has).
fn fence_of(line: &str) -> Option<(char, usize, bool)> {
    let text = bare(line);
    let t = text.trim_start_matches(' ');
    if text.len() - t.len() > 3 {
        return None;
    }
    let marker = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = t.chars().take_while(|c| *c == marker).count();
    if n < 3 {
        return None;
    }
    let rest = &t[n..];
    if marker == '`' && rest.contains('`') {
        return None;
    }
    Some((marker, n, !rest.trim().is_empty()))
}

/// Tracks fenced code blocks: a fence closes only with the same marker, at least as long,
/// and nothing after it (CommonMark).
#[derive(Default)]
struct Fences(Option<(char, usize)>);

impl Fences {
    /// Whether `line` is inside a code block or is one of its fences.
    fn code(&mut self, line: &str) -> bool {
        match (self.0, fence_of(line)) {
            (None, Some((marker, n, _))) => {
                self.0 = Some((marker, n));
                true
            }
            (None, None) => false,
            (Some((marker, n)), Some((m, k, info))) if m == marker && k >= n && !info => {
                self.0 = None;
                true
            }
            (Some(_), _) => true,
        }
    }
}

/// One card of a board file: its lines `[start, end)`.
#[derive(Debug, Clone)]
pub struct ItemSpan {
    pub start: usize,
    pub end: usize,
    pub has_box: bool,
    pub done: bool,
    pub title: String,
}

/// One `## heading` column of a board file.
#[derive(Debug, Clone)]
pub struct ColumnSpan {
    pub name: String,
    pub heading: usize,
    /// The first line after this column (the next heading, or the board's end).
    pub end: usize,
    pub items: Vec<ItemSpan>,
}

/// A board file's columns, and where its board part ends (an `***` archive line or the
/// `%% kanban:settings` block start it; everything from there on is kept as it is).
#[derive(Debug, Clone)]
pub struct BoardSpan {
    pub columns: Vec<ColumnSpan>,
    pub end: usize,
}

pub fn board_spans(lines: &[String]) -> BoardSpan {
    let start = front_matter(lines).body_start();
    let mut columns: Vec<ColumnSpan> = Vec::new();
    let mut end = lines.len();
    let mut fences = Fences::default();
    let mut i = start;
    while i < lines.len() {
        let line = &lines[i];
        let text = bare(line);
        if fences.code(line) {
            i += 1;
            continue;
        }
        if text.trim() == "***" || text.trim_start().starts_with("%% kanban:settings") {
            end = i;
            break;
        }
        if let Some(name) = text.strip_prefix("## ") {
            if let Some(last) = columns.last_mut() {
                last.end = i;
            }
            columns.push(ColumnSpan {
                name: name.trim().to_string(),
                heading: i,
                end: lines.len(),
                items: Vec::new(),
            });
            i += 1;
            continue;
        }
        if let (Some(column), Some((has_box, done, title))) = (columns.last_mut(), list_item(line))
        {
            let mut j = i + 1;
            while j < lines.len() {
                let next = bare(&lines[j]);
                if !next.trim().is_empty() && next.starts_with([' ', '\t']) {
                    j += 1;
                } else {
                    break;
                }
            }
            column.items.push(ItemSpan {
                start: i,
                end: j,
                has_box,
                done,
                title: title.to_string(),
            });
            i = j;
            continue;
        }
        i += 1;
    }
    if let Some(last) = columns.last_mut() {
        last.end = last.end.min(end);
    }
    BoardSpan { columns, end }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOARD: &str = "---\nkanban-plugin: board\n---\n\n## Todo\n\n- [ ] One #a\n  more about one\n- [x] Two\n\n## Doing\n\n**Complete**\n- Three\n\n```\n## not a column\n- not a card\n```\n\n***\n\n## Archive\n\n- [x] Old\n\n%% kanban:settings\n```\n{}\n```\n%%\n";

    #[test]
    fn a_board_file_reads_as_columns_and_cards() {
        let l = lines(BOARD);
        let b = board_spans(&l);
        assert_eq!(b.columns.len(), 2);
        assert_eq!(b.columns[0].name, "Todo");
        let todo = &b.columns[0].items;
        assert_eq!(todo.len(), 2);
        assert_eq!((todo[0].start, todo[0].end), (6, 8));
        assert_eq!(todo[0].title, "One #a");
        assert!(todo[1].done && todo[1].has_box);
        let doing = &b.columns[1].items;
        assert_eq!(doing.len(), 1);
        assert!(!doing[0].has_box);
        assert_eq!(bare(&l[b.end]), "***");
        assert_eq!(b.columns[1].end, b.end);
    }

    #[test]
    fn a_fence_closes_only_with_its_own_marker() {
        let text = "## Todo\n\n````markdown\n```\n## not a column\n- [ ] not a card\n```\n````\n- [ ] real\n~~~\n- [ ] code\n~~~\n";
        let b = board_spans(&lines(text));
        assert_eq!(b.columns.len(), 1);
        let titles: Vec<&str> = b.columns[0]
            .items
            .iter()
            .map(|i| i.title.as_str())
            .collect();
        assert_eq!(titles, ["real"]);
    }

    #[test]
    fn quoted_values_read_back_as_written() {
        let value = "Garden: \"spring\" \\ ok";
        let l = lines(&format!(
            "---\ntitle: {}\nother: 'it''s'\n---\n",
            yaml_scalar(value)
        ));
        let fm = front_matter(&l);
        assert_eq!(fm.get("title"), Some(value));
        assert_eq!(fm.get("other"), Some("it's"));
    }

    #[test]
    fn front_matter_values_and_scalars() {
        let l = lines("---\nstatus: \"In progress\"\ntitle: Hi\ntags:\n  - x\n---\n# Head\n");
        let fm = front_matter(&l);
        assert_eq!(fm.get("status"), Some("In progress"));
        assert_eq!(fm.line_of("title"), Some(2));
        assert_eq!(yaml_scalar("doing"), "doing");
        assert_eq!(yaml_scalar("yes"), "\"yes\"");
        assert_eq!(yaml_scalar("a: b"), "\"a: b\"");
    }
}
