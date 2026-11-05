//! The small part of Dockerfile syntax a recipe check needs: logical instructions
//! (continued lines joined, comments dropped), heredoc bodies, `COPY`/`ADD`
//! sources and shell words.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    /// 1-based line of the instruction's first line.
    pub line: usize,
    /// Upper-case keyword (`RUN`, `COPY`, ...).
    pub keyword: String,
    /// Everything after the keyword, continued lines joined with a space.
    pub args: String,
    /// Heredoc bodies the instruction opened, as `(word, body)`.
    pub heredocs: Vec<(String, String)>,
    /// A heredoc marker this parser cannot read exactly, or a heredoc without its
    /// closing word: the lines after it may not be what BuildKit reads.
    pub unreadable_heredoc: bool,
}

/// What a word of an instruction's arguments says about heredocs.
#[derive(Debug, PartialEq, Eq)]
enum Marker {
    /// Not a heredoc marker (a herestring `<<<`, or no `<<` at the word's start).
    None,
    /// `<<EOF`, `<<-EOF`, `<<'EOF'`, `<<"EOF"`: the word, and whether tabs are stripped.
    Heredoc(String, bool),
    /// Starts like a heredoc but is not a plain marker (`<<EOF>file`, `<<$X`).
    Unsupported,
}

/// BuildKit reads a heredoc only from a whole word (quotes kept) that starts with
/// optional digits and `<<`; `cat<<EOF`, `"<<EOF"` and `$((1<<X))` are not
/// heredocs. A marker this parser cannot read exactly is `Unsupported`, so the
/// check refuses it instead of reading other instructions than BuildKit does.
fn marker(word: &str) -> Marker {
    let Some(rest) = word
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .strip_prefix("<<")
    else {
        return Marker::None;
    };
    if rest.starts_with('<') {
        return Marker::None;
    }
    let strip_tabs = rest.starts_with('-');
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    let name = ['\'', '"']
        .iter()
        .find_map(|q| rest.strip_prefix(*q).and_then(|r| r.strip_suffix(*q)))
        .unwrap_or(rest);
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Marker::Heredoc(name.to_owned(), strip_tabs)
    } else {
        Marker::Unsupported
    }
}

/// Split at unquoted whitespace, keeping quotes and escapes in the words.
fn raw_words(args: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = args.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                continue;
            }
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') => {
                word.push(c);
                if let Some(next) = chars.next() {
                    word.push(next);
                }
                continue;
            }
            _ => {}
        }
        word.push(c);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The parser directives at the top of the file (`# syntax=…`, `# escape=…`), as
/// `(line, lower-case name)`. They end at the first line that is not one.
pub fn directives(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let Some((name, _)) = line
            .trim()
            .strip_prefix('#')
            .and_then(|rest| rest.split_once('='))
        else {
            break;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric()) {
            break;
        }
        out.push((index + 1, name.to_ascii_lowercase()));
    }
    out
}

pub fn instructions(text: &str) -> Vec<Instruction> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let first = lines[index].trim();
        if first.is_empty() || first.starts_with('#') {
            index += 1;
            continue;
        }
        let start = index;
        let mut joined = String::new();
        loop {
            let line = lines[index].trim_end();
            index += 1;
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') && !joined.is_empty() {
                if index >= lines.len() {
                    break;
                }
                continue; // A comment inside a continued instruction.
            }
            match line.strip_suffix('\\') {
                Some(head) if index < lines.len() => {
                    joined.push_str(head.trim());
                    joined.push(' ');
                }
                _ => {
                    joined.push_str(trimmed);
                    break;
                }
            }
        }
        let (keyword, args) = joined
            .split_once(char::is_whitespace)
            .map_or((joined.as_str(), ""), |(k, a)| (k, a.trim()));
        let keyword = keyword.to_ascii_uppercase();
        let mut heredocs = Vec::new();
        let mut unreadable_heredoc = false;
        let markers = if matches!(keyword.as_str(), "RUN" | "COPY" | "ADD") {
            raw_words(args).iter().map(|w| marker(w)).collect()
        } else {
            Vec::new()
        };
        for marker in markers {
            let (word, strip_tabs) = match marker {
                Marker::None => continue,
                Marker::Unsupported => {
                    unreadable_heredoc = true;
                    continue;
                }
                Marker::Heredoc(word, strip_tabs) => (word, strip_tabs),
            };
            let mut body = String::new();
            let mut closed = false;
            while index < lines.len() {
                let line = lines[index];
                index += 1;
                let line = if strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                if line.trim_end() == word {
                    closed = true;
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            unreadable_heredoc |= !closed;
            heredocs.push((word, body));
        }
        out.push(Instruction {
            line: start + 1,
            keyword,
            args: args.to_owned(),
            heredocs,
            unreadable_heredoc,
        });
    }
    out
}

/// A `COPY`/`ADD` instruction's sources and destination, or `None` for one that
/// reads another stage or image (`--from`).
pub struct Copy {
    pub sources: Vec<String>,
    pub destination: String,
}

pub fn copy(instruction: &Instruction) -> Option<Copy> {
    let words: Vec<&str> = instruction.args.split_whitespace().collect();
    if words.iter().any(|word| word.starts_with("--from")) {
        return None;
    }
    let words: Vec<&str> = words.into_iter().filter(|w| !w.starts_with("--")).collect();
    let words: Vec<String> = match words.first() {
        // The JSON form: COPY ["a", "b", "dest"].
        Some(first) if first.starts_with('[') => serde_json::from_str(&words.join(" ")).ok()?,
        _ => words.iter().map(|w| (*w).to_owned()).collect(),
    };
    let (destination, sources) = words.split_last()?;
    Some(Copy {
        sources: sources.to_vec(),
        destination: destination.clone(),
    })
}

/// A shell token: a word (with whether any part of it was subject to expansion)
/// or an operator (`&&`, `||`, `;`, `|`, `>`, `>>`, `<`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Word { text: String, expands: bool },
    Op(String),
}

/// Split shell text into words and operators: single and double quotes, backslash
/// escapes. Enough to read a `printf`/`echo`/`cat` redirect; not a shell.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut expands = false;
    let mut chars = text.chars().peekable();
    let finish =
        |out: &mut Vec<Token>, word: &mut String, in_word: &mut bool, expands: &mut bool| {
            if *in_word {
                out.push(Token::Word {
                    text: std::mem::take(word),
                    expands: *expands,
                });
            }
            *in_word = false;
            *expands = false;
        };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    word.push(c);
                }
            }
            '"' => {
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => {
                            word.push(chars.next().unwrap_or_default());
                        }
                        '$' | '`' => {
                            expands = true;
                            word.push(c);
                        }
                        _ => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            '$' | '`' | '*' | '?' => {
                in_word = true;
                expands = true;
                word.push(c);
            }
            c if c.is_whitespace() => finish(&mut out, &mut word, &mut in_word, &mut expands),
            '&' | '|' | ';' | '>' | '<' => {
                finish(&mut out, &mut word, &mut in_word, &mut expands);
                let mut op = c.to_string();
                if let Some(&next) = chars.peek()
                    && (next == c && c != ';')
                {
                    op.push(next);
                    chars.next();
                }
                if op == "<<" {
                    // A heredoc marker stays a word: `<<EOF`.
                    let mut marker = op;
                    while let Some(&next) = chars.peek() {
                        if next.is_whitespace() {
                            break;
                        }
                        marker.push(next);
                        chars.next();
                    }
                    out.push(Token::Word {
                        text: marker,
                        expands: false,
                    });
                } else {
                    out.push(Token::Op(op));
                }
            }
            _ => {
                in_word = true;
                word.push(c);
            }
        }
    }
    finish(&mut out, &mut word, &mut in_word, &mut expands);
    out
}

/// Simple commands of `tokens`, split at `&&`, `||`, `;` and `|`.
pub fn commands(tokens: &[Token]) -> Vec<&[Token]> {
    tokens
        .split(
            |t| matches!(t, Token::Op(op) if matches!(op.as_str(), "&&" | "||" | ";" | "|" | "&")),
        )
        .filter(|command| !command.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_continued_lines_and_reads_heredocs() {
        let text = "# syntax=docker/dockerfile:1\nARG BASE\nFROM ${BASE}\nRUN a \\\n  # note\n  && b\n\
                    COPY <<'VERIFY' /etc/x\n#!/bin/sh\necho hi\nVERIFY\nWORKDIR /sandbox\n";
        let parsed = instructions(text);
        let summary: Vec<(usize, &str, &str)> = parsed
            .iter()
            .map(|i| (i.line, i.keyword.as_str(), i.args.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (2, "ARG", "BASE"),
                (3, "FROM", "${BASE}"),
                (4, "RUN", "a && b"),
                (7, "COPY", "<<'VERIFY' /etc/x"),
                (11, "WORKDIR", "/sandbox"),
            ]
        );
        assert_eq!(
            parsed[3].heredocs,
            [("VERIFY".into(), "#!/bin/sh\necho hi\n".into())]
        );
    }

    #[test]
    fn tokenizes_quotes_operators_and_expansion() {
        let words = |text: &str| -> Vec<Token> { tokens(text) };
        assert_eq!(
            words(r#"printf 'A=1\nB=$x\n' > /f && echo "C=$HOME" >> /g"#),
            [
                Token::Word {
                    text: "printf".into(),
                    expands: false
                },
                Token::Word {
                    text: r"A=1\nB=$x\n".into(),
                    expands: false
                },
                Token::Op(">".into()),
                Token::Word {
                    text: "/f".into(),
                    expands: false
                },
                Token::Op("&&".into()),
                Token::Word {
                    text: "echo".into(),
                    expands: false
                },
                Token::Word {
                    text: "C=$HOME".into(),
                    expands: true
                },
                Token::Op(">>".into()),
                Token::Word {
                    text: "/g".into(),
                    expands: false
                },
            ]
        );
        assert_eq!(commands(&words("a; b && c | d")).len(), 4);
        assert!(matches!(&words("cat <<EOF > /f")[1], Token::Word { text, .. } if text == "<<EOF"));
    }
}
