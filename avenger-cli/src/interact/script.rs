//! Parse a line at a time. A repeat holds its lines, never its expanded frames.

use avenger_eventstream::window::{Key, MouseButton, NamedKey};

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq)]
pub(super) enum Log {
    Off,
    Changes,
    Frames,
}

#[derive(Debug)]
pub(super) struct Line {
    pub number: usize,
    pub text: String,
    pub step: Step,
}

#[derive(Debug)]
pub(super) enum Step {
    Input(Vec<Input>, u64),
    Show(Report),
    Shot(String),
    Log(Log),
    Repeat(u32),
    End,
}

#[derive(Debug)]
pub(super) enum Report {
    Charts,
    Variables(Option<String>),
    Selections(Option<String>),
    Events,
    Rows(Option<usize>),
    Query { sql: String, limited: bool },
}

#[derive(Debug)]
pub(super) struct Input {
    pub action: Action,
    pub modifiers: Vec<NamedKey>,
}

#[derive(Debug)]
pub(super) enum Action {
    Move([f32; 2]),
    TimedMove([f32; 2]),
    Button(MouseButton, bool),
    Click([f32; 2], MouseButton),
    Scroll([f32; 2], [f32; 2]),
    Key(Key, bool),
    Type(Vec<char>),
    Leave,
    Resize([f32; 2]),
    Wait,
}

fn key(name: &str) -> Result<Key, String> {
    use NamedKey::*;
    if name.chars().count() == 1 {
        return Ok(Key::Character(name.chars().next().unwrap()));
    }
    if name == "Meta" {
        return Ok(Key::Named(Super));
    }
    [
        F1,
        F2,
        F3,
        F4,
        F5,
        F6,
        F7,
        F8,
        F9,
        F10,
        F11,
        F12,
        ArrowDown,
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        End,
        Home,
        PageDown,
        PageUp,
        Backspace,
        Delete,
        Enter,
        Escape,
        Tab,
        Space,
        Alt,
        CapsLock,
        Control,
        Shift,
        Super,
        MediaPlayPause,
        MediaStop,
        MediaTrackNext,
        MediaTrackPrevious,
        AudioVolumeDown,
        AudioVolumeMute,
        AudioVolumeUp,
    ]
    .into_iter()
    .find(|k| format!("{k:?}") == name)
    .map(Key::Named)
    .ok_or_else(|| format!("unknown key {name:?}"))
}

fn frames(word: &str, fps: u32) -> Result<u64, String> {
    if let Some(count) = word.strip_suffix('f') {
        return count.parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| {
            format!("expected a positive whole number of frames like 30f, got {word:?}")
        });
    }
    let (value, units) = if let Some(ms) = word.strip_suffix("ms") {
        (ms, 1000.)
    } else if let Some(s) = word.strip_suffix('s') {
        (s, 1.)
    } else {
        return Err("a duration ends in f, ms or s (for example 30f, 250ms or 1s)".into());
    };
    let n = value.parse::<f64>().unwrap_or(f64::NAN) * f64::from(fps) / units;
    if n > 0. && n < u64::MAX as f64 {
        Ok(n.ceil() as u64)
    } else {
        Err(format!("invalid duration {word:?}"))
    }
}

fn number(word: &str) -> Result<f32, String> {
    word.parse::<f32>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("expected a number, found {word:?}"))
}

fn position(x: &str, y: &str) -> Result<[f32; 2], String> {
    Ok([number(x)?, number(y)?])
}

fn button(words: &[&str]) -> Result<MouseButton, String> {
    match words {
        [] | ["left"] => Ok(MouseButton::Left),
        ["right"] => Ok(MouseButton::Right),
        ["middle"] => Ok(MouseButton::Middle),
        _ => Err("expected left, middle or right".into()),
    }
}

fn input(text: &str, fps: u32, recording: bool) -> Result<(Input, u64), String> {
    use Action::*;
    let mut modifiers = Vec::new();
    let mut words: Vec<_> = text.split_whitespace().collect();
    while let [_, .., last] = &words[..] {
        let modifier = match *last {
            "+shift" => NamedKey::Shift,
            "+ctrl" => NamedKey::Control,
            "+meta" => NamedKey::Super,
            "+alt" => NamedKey::Alt,
            _ => break,
        };
        if !modifiers.contains(&modifier) {
            modifiers.push(modifier);
        }
        words.pop();
    }
    let mut over = None;
    if let ["move" | "scroll", .., "over", d] = words.as_slice() {
        over = Some(frames(d, fps)?);
        words.truncate(words.len() - 2);
    }
    let (action, count) = match words.as_slice() {
        ["move", x, y] => match over {
            // Even a duration of one frame requires a starting position.
            Some(n) => (TimedMove(position(x, y)?), n),
            None => (Move(position(x, y)?), 1),
        },
        [command @ ("down" | "up"), x, y, ..] if position(x, y).is_ok() => {
            let mut replacement = format!("move {x} {y}; {command}");
            for arg in text.split_whitespace().skip(3) {
                replacement.push(' ');
                replacement.push_str(arg);
            }
            return Err(format!(
                "{command} uses the current pointer position. Use `{replacement}` instead"
            ));
        }
        ["down" | "up", rest @ ..] => (Button(button(rest)?, words[0] == "down"), 1),
        ["click" | "dblclick", x, y, rest @ ..] => (
            Click(position(x, y)?, button(rest)?),
            if words[0] == "click" { 2 } else { 4 },
        ),
        ["scroll", x, y, dy, rest @ ..] => {
            let dx = match rest {
                [] => 0.,
                ["dx", dx] => number(dx)?,
                _ => return Err("expected scroll X Y DY [dx DX] [over DURATION]".into()),
            };
            (
                Scroll(position(x, y)?, [dx, number(dy)?]),
                over.unwrap_or(1),
            )
        }
        ["key" | "keydown" | "keyup", name] => (
            Key(key(name)?, words[0] != "keyup"),
            if words[0] == "key" { 2 } else { 1 },
        ),
        ["type", ..] => {
            let raw = text["type".len()..].trim();
            let s = serde_json::from_str::<String>(raw)
                .map_err(|_| "type expects text in double quotes")?;
            let chars: Vec<_> = s.chars().collect();
            let n = chars.len() as u64 * 2;
            (Type(chars), n)
        }
        ["wait", d] => (Wait, frames(d, fps)?),
        ["leave"] => (Leave, 1),
        ["resize", w, h] => {
            if recording {
                return Err("resize is unavailable during recording".into());
            }
            let size = position(w, h)?;
            if size.iter().any(|v| *v < 1.) {
                return Err("the dimensions must be at least one pixel".into());
            }
            (Resize(size), 1)
        }
        _ => return Err(format!("invalid input {text:?}")),
    };
    if !modifiers.is_empty() && !matches!(action, Button(..) | Click(..) | Scroll(..) | Key(..)) {
        return Err("this input takes no modifiers".into());
    }
    Ok((Input { action, modifiers }, count))
}

pub(super) fn parse(
    raw: &str,
    number: usize,
    fps: u32,
    recording: bool,
) -> Result<Option<Line>, String> {
    let raw = raw.trim();
    let mut words = raw.split_whitespace();
    let query = words.next() == Some("show") && words.next() == Some("query");
    let mut parts = Vec::new();
    let mut start = 0;
    let mut end = raw.len();
    if !query {
        let (mut quoted, mut escape) = (false, false);
        for (i, c) in raw.char_indices() {
            if escape {
                escape = false;
                continue;
            }
            match c {
                '\\' if quoted => escape = true,
                '"' => quoted = !quoted,
                '#' if !quoted => {
                    end = i;
                    break;
                }
                ';' if !quoted => {
                    parts.push(raw[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    let text = raw[..end].trim_end();
    if text.is_empty() {
        return Ok(None);
    }
    parts.push(raw[start..end].trim());
    let words: Vec<_> = text.split_whitespace().collect();
    use Report::*;
    use Step::*;
    let step = if query {
        let sql = text[4..].trim_start()[5..].trim();
        if sql.is_empty() {
            return Err("show query needs a query".into());
        }
        let parsed = avenger_sql_syntax::parse(sql);
        if !parsed.ok() {
            return Err(parsed.diagnostics()[0].message.clone());
        }
        use avenger_sql_syntax::ast;
        let root = parsed.script().ok_or("expected one query")?;
        let mut statements = root.stmts();
        let (Some(ast::Stmt::Query(query)), None) = (statements.next(), statements.next()) else {
            return Err("show query takes exactly one query".into());
        };
        // Only the final pipe bounds the output. A join after a LIMIT can expand it again.
        let limited = matches!(
            query.pipe_operators().last(),
            Some(ast::PipeOperator::PipeLimit(_))
        );
        Show(Query {
            sql: sql.into(),
            limited,
        })
    } else if parts.len() > 1 {
        let mut joined = Vec::new();
        for part in parts {
            let (action, n) = input(part, fps, recording)?;
            if n != 1 {
                return Err("only inputs taking one frame can be joined".into());
            }
            joined.push(action);
        }
        Input(joined, 1)
    } else {
        match words.as_slice() {
            ["show", "charts"] => Show(Charts),
            ["show", "variables"] => Show(Variables(None)),
            ["show", "variable", name] => Show(Variables(Some((*name).into()))),
            ["show", "selections"] => Show(Selections(None)),
            ["show", "selection", name] => Show(Selections(Some((*name).into()))),
            ["show", "events"] => Show(Events),
            ["show", "rows"] => Show(Rows(None)),
            ["show", "rows", n] => Show(Rows(Some(
                n.parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("expected a chart number starting at 1")?,
            ))),
            ["shot", ..] => {
                let raw = text["shot".len()..].trim_start();
                let path = if raw.starts_with('"') {
                    serde_json::from_str::<String>(raw)
                        .map_err(|e| format!("invalid quoted shot path: {e}"))?
                } else if words.len() == 2 {
                    raw.to_owned()
                } else {
                    return Err(
                        "shot expects one path. Use double quotes around paths with spaces".into(),
                    );
                };
                if path.is_empty() {
                    return Err("shot needs a nonempty path".into());
                }
                crate::render::Format::of(std::path::Path::new(&path))?;
                Shot(path)
            }
            ["repeat", n] => Repeat(
                n.parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("repeat needs a positive count")?,
            ),
            ["end"] => End,
            ["log", level] => Log(<self::Log as clap::ValueEnum>::from_str(level, false)?),
            _ => {
                let (action, n) = input(text, fps, recording)?;
                Input(vec![action], n)
            }
        }
    };
    Ok(Some(Line {
        number,
        text: text.into(),
        step,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_accepts_a_bare_path_or_one_json_string() {
        for (line, expected) in [
            ("shot chart.png # comment", "chart.png"),
            (r#"shot "chart.png""#, "chart.png"),
            (
                r#"shot "plots/my  frame #1; λ.svg" # comment"#,
                "plots/my  frame #1; λ.svg",
            ),
            (r#"shot "a \"quote\"; #1\u002epdf""#, r#"a "quote"; #1.pdf"#),
            (r#"shot "C:\\my charts\\a.png""#, r"C:\my charts\a.png"),
        ] {
            let parsed = parse(line, 1, 120, false).unwrap().unwrap();
            assert!(
                matches!(parsed.step, Step::Shot(path) if path == expected),
                "{line}"
            );
        }
        for bad in [
            "shot",
            "shot two words.png",
            r#"shot """#,
            r#"shot "missing quote.png"#,
            r#"shot "bad\q.png""#,
            r#"shot "a.png" b.svg"#,
            r#"shot "no.jpg""#,
            r#"shot "a.svg"; key Space"#,
        ] {
            assert!(parse(bad, 1, 120, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn counts_frames_and_keeps_quoted_separators() {
        for (text, n) in [
            ("move 1 2 over 100ms", 12),
            ("scroll -1 2 3.5 over 0.2s +shift", 24),
            ("key Space", 2),
            ("move 1 2; down; move 4 5 # press", 1),
            ("down +shift", 1),
            ("up right +ctrl", 1),
            ("down middle", 1),
            ("dblclick 1 2 right", 4),
            ("wait 11ms", 2),
            ("wait 30f", 30),
            ("move 1 2 over 7f", 7),
            ("scroll 1 2 3 over 1f +shift", 1),
            ("type \"λ;#\\n\" # text", 8),
            ("leave", 1),
            ("resize 60 90", 1),
        ] {
            let line = parse(text, 3, 120, false).unwrap().unwrap();
            assert!(
                matches!(line.step, Step::Input(_,count) if count==n),
                "{text}"
            );
        }
        for bad in [
            "key Foo",
            "down 1 2",
            "up 1 2 right",
            "down other",
            "click",
            "move NaN 3",
            "move 1 2; click 1 2",
            "wait -1s",
            "wait 0f",
            "wait -1f",
            "move 0 0 over 1.5f",
            "scroll 0 0 1 dx",
            "scroll 0 0 1 dx NaN",
            "scroll 0 0 1 over 18446744073709551616f",
            "repeat 0",
            "show rows 0",
            "log all",
            "shot no.jpg",
        ] {
            assert!(parse(bad, 1, 120, false).is_err(), "{bad}");
        }
        assert!(
            matches!(parse("show query FROM UNNEST([1]) |> SELECT '#' AS s -- keep",1,120,false).unwrap().unwrap().step,
            Step::Show(Report::Query { sql, limited: false }) if sql=="FROM UNNEST([1]) |> SELECT '#' AS s -- keep")
        );
        assert!(parse("down 10 20 right +shift", 1, 120, false)
            .unwrap_err()
            .contains("move 10 20; down right +shift"));
        assert!(parse("show query SET a = 2", 1, 120, false).is_err());
        assert!(parse("resize 500 300", 1, 120, true).is_err());
    }
}
