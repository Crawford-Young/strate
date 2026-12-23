//! `claude` launch commands in a Bash or PowerShell command: `claude --bg`
//! (#108), which starts a background session, with the name and resumed
//! session it gives, and `claude --cloud` (#113), which starts a cloud one,
//! with its name and task.

/// One `claude --bg` (or `--background`) invocation in a shell command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Launch {
    /// `-n X` / `--name X` / `--name=X`.
    pub name: Option<String>,
    /// `-r X` / `--resume X` / `--resume=X`: the session it continues.
    pub resume: Option<String>,
}

/// One invocation in a shell command that starts a cloud session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CloudLaunch {
    /// `-n X` / `--name X` / `--name=X`.
    pub name: Option<String>,
    /// The task it was given, as written; `None` when the command does not
    /// hold it (none, or a shell expansion).
    pub task: Option<String>,
}

/// `claude` subcommands: a command naming one launches no session.
const SUBCOMMANDS: &[&str] = &[
    "agents",
    "attach",
    "config",
    "doctor",
    "install",
    "mcp",
    "migrate-installer",
    "plugin",
    "setup-token",
    "update",
];

/// Words that run the command after them.
const PREFIXES: &[&str] = &["nohup", "exec", "env", "command"];

/// `timeout` options that take a value as the next word.
const TIMEOUT_VALUED: &[&str] = &["-s", "-k", "--signal", "--kill-after"];

/// Every background launch in `command`, in order: each simple command
/// whose program is `claude`, `claude.exe` or `claude.cmd` (bare, or a
/// path ending in one, quoted or not) with a `--bg` or `--background` flag,
/// after any environment assignments and `nohup`, `exec`, `env`, `command`
/// or `timeout [options] <duration>`. Arguments after `--` are not flags.
/// Text in quotes, comments (`#`, PowerShell `<# … #>`) and heredoc or
/// here-string bodies is never a command. A heuristic: `env` and `command`
/// options, `xargs`, `cmd /c`, `Start-Process` and `$( … )` are not read.
pub fn launches(command: &str) -> Vec<Launch> {
    simple_commands(command)
        .iter()
        .filter_map(|words| launch(words))
        .collect()
}

/// Every cloud launch in `command`, in order, its commands read as
/// [`launches`] reads them: `--cloud` (or `--remote`, its older name), or
/// `-p` with `--environment <id>`. One whose `--cloud` names a session (its
/// id or its claude.ai/code page) reaches an existing session, so it is no
/// launch; nor is `-p` with a `--cloud` only the shell knows the value of.
pub fn cloud_launches(command: &str) -> Vec<CloudLaunch> {
    simple_commands(command)
        .iter()
        .filter_map(|words| cloud_launch(claude_args(words)?))
        .collect()
}

/// The cloud launch `claude` with `args` makes, if any.
fn cloud_launch(args: &[String]) -> Option<CloudLaunch> {
    let mut name = None;
    let (mut cloud, mut print, mut environment) = (false, false, false);
    // The words that may be the task, by what they follow.
    let (mut of_cloud, mut of_print, mut bare) = (None, None, None);
    let mut at = args
        .iter()
        .map(String::as_str)
        .take_while(|w| !is_redirect(w))
        .peekable();
    while let Some(arg) = at.next() {
        let (flag, joined) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        if flag == "--" {
            bare = bare.or(at.next());
            break;
        }
        if !flag.starts_with('-') {
            bare = bare.or(Some(arg));
            continue;
        }
        let value = joined.or_else(|| at.next_if(|w| !w.starts_with('-')));
        match flag {
            "--cloud" | "--remote" => (cloud, of_cloud) = (true, value),
            "-p" | "--print" => (print, of_print) = (true, value),
            "--environment" => environment = value.is_some(),
            "-n" | "--name" => name = value,
            _ => {}
        }
    }
    let task = of_cloud.or(of_print).or(bare);
    let existing =
        cloud && (task.is_some_and(names_session) || print && of_cloud.is_some_and(is_expansion));
    if existing || !(cloud || print && environment) {
        return None;
    }
    let given = |word: Option<&str>| {
        word.filter(|w| !w.trim().is_empty() && !is_expansion(w))
            .map(str::to_string)
    };
    Some(CloudLaunch {
        name: given(name),
        task: given(task),
    })
}

/// Whether `word` is a cloud session's id or its claude.ai/code page.
fn names_session(word: &str) -> bool {
    let page = word.strip_prefix("https://").unwrap_or(word);
    let id = page.strip_prefix("claude.ai/code/").unwrap_or(page);
    id.starts_with("session_") && !id.contains(char::is_whitespace)
}

/// Whether `word` starts with a value only the shell knows.
fn is_expansion(word: &str) -> bool {
    word.starts_with(['$', '`'])
}

/// `>`, `2>`, `<`: what follows is a file, not an argument.
fn is_redirect(word: &str) -> bool {
    word.trim_start_matches(|c: char| c.is_ascii_digit())
        .starts_with(['>', '<'])
}

/// Where the program of simple command `words` sits, past its prefixes.
fn program_at(words: &[String]) -> Option<usize> {
    let mut at = 0;
    loop {
        let word = words.get(at)?.as_str();
        if PREFIXES.contains(&word) || is_assignment(word) {
            at += 1;
        } else if word == "timeout" {
            at += 1;
            while let Some(option) = words.get(at).filter(|w| w.starts_with('-')) {
                at += if TIMEOUT_VALUED.contains(&option.as_str()) {
                    2
                } else {
                    1
                };
            }
            // Its duration.
            at += 1;
        } else {
            return Some(at);
        }
    }
}

/// The arguments of `words` (one simple command) when it runs `claude`
/// itself, not a subcommand.
fn claude_args(words: &[String]) -> Option<&[String]> {
    let start = program_at(words)?;
    let program = words[start]
        .rsplit(['/', '\\'])
        .next()?
        .to_ascii_lowercase();
    if !matches!(program.as_str(), "claude" | "claude.exe" | "claude.cmd") {
        return None;
    }
    let args = &words[start + 1..];
    if args
        .first()
        .is_some_and(|a| SUBCOMMANDS.contains(&a.as_str()))
    {
        return None;
    }
    Some(args)
}

/// The background launch `words` (one simple command) make, if any.
fn launch(words: &[String]) -> Option<Launch> {
    let args = claude_args(words)?;
    let mut out = Launch::default();
    let mut background = false;
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        match arg.as_str() {
            "--" => break,
            "--bg" | "--background" => background = true,
            "-n" | "--name" => out.name = at.next().cloned(),
            "-r" | "--resume" => out.resume = at.next().cloned(),
            _ => {
                if let Some(v) = arg.strip_prefix("--name=") {
                    out.name = Some(v.to_string());
                } else if let Some(v) = arg.strip_prefix("--resume=") {
                    out.resume = Some(v.to_string());
                }
            }
        }
    }
    background.then_some(out)
}

/// `NAME=value`: an environment assignment before the program.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with('-')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// `command` split into simple commands, each a list of words with their
/// quotes removed. `;`, `&`, `|`, `(`, `)` and newlines separate commands;
/// `#` at a word's start comments to the line's end, and `<#` to the next
/// `#>` (PowerShell's block comment); a heredoc's body
/// (`<<EOF` up to its `EOF` line) and a PowerShell here-string (`@'` up to
/// `'@`) are skipped. Bash quoting, except that an unquoted backslash
/// escapes only whitespace, a quote or a separator, so a Windows path
/// keeps its backslashes.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let chars: Vec<char> = command.chars().collect();
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut heredocs: Vec<String> = Vec::new();
    let mut i = 0;
    let end = |out: &mut Vec<Vec<String>>, word: &mut Option<String>| {
        if let Some(w) = word.take() {
            out.last_mut().expect("a command").push(w);
        }
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    w.push(chars[i]);
                    i += 1;
                }
            }
            '"' => {
                let w = word.get_or_insert_with(String::new);
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\'
                        && chars
                            .get(i + 1)
                            .is_some_and(|n| matches!(n, '$' | '`' | '"' | '\\' | '\n'))
                    {
                        i += 1;
                    }
                    w.push(chars[i]);
                    i += 1;
                }
            }
            '\\' => match chars.get(i + 1) {
                Some('\n') => i += 1,
                Some(&n) if n.is_whitespace() || "'\";&|()#".contains(n) => {
                    word.get_or_insert_with(String::new).push(n);
                    i += 1;
                }
                _ => word.get_or_insert_with(String::new).push(c),
            },
            '#' if word.is_none() => {
                while i + 1 < chars.len() && chars[i + 1] != '\n' {
                    i += 1;
                }
            }
            '<' if word.is_none() && chars.get(i + 1) == Some(&'#') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '#' && chars.get(i + 1) == Some(&'>')) {
                    i += 1;
                }
                i += 1;
            }
            '@' if word.is_none() && matches!(chars.get(i + 1), Some('\'' | '"')) => {
                let close = [chars[i + 1], '@'];
                i += 2;
                while i < chars.len()
                    && !(chars[i] == '\n' && chars.get(i + 1..i + 3) == Some(&close[..]))
                {
                    i += 1;
                }
                i += 2;
                word = Some(String::new());
            }
            '<' if chars.get(i + 1) == Some(&'<') && chars.get(i + 2) != Some(&'<') => {
                end(&mut out, &mut word);
                i += 2;
                if chars.get(i) == Some(&'-') {
                    i += 1;
                }
                while chars.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
                    i += 1;
                }
                let mut delimiter = String::new();
                while let Some(&c) = chars.get(i) {
                    if c.is_whitespace() || ";&|<>()".contains(c) {
                        break;
                    }
                    if c != '\'' && c != '"' {
                        delimiter.push(c);
                    }
                    i += 1;
                }
                heredocs.push(delimiter);
                continue;
            }
            '\n' => {
                end(&mut out, &mut word);
                out.push(Vec::new());
                for delimiter in heredocs.drain(..) {
                    loop {
                        let start = i + 1;
                        let stop = chars[start.min(chars.len())..]
                            .iter()
                            .position(|c| *c == '\n')
                            .map_or(chars.len(), |p| start + p);
                        let line: String = chars[start.min(stop)..stop].iter().collect();
                        i = stop;
                        if line.trim() == delimiter || stop >= chars.len() {
                            break;
                        }
                    }
                }
            }
            ';' | '&' | '|' | '(' | ')' => {
                end(&mut out, &mut word);
                out.push(Vec::new());
            }
            c if c.is_whitespace() => end(&mut out, &mut word),
            c => word.get_or_insert_with(String::new).push(c),
        }
        i += 1;
    }
    end(&mut out, &mut word);
    out.retain(|words| !words.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> Launch {
        Launch {
            name: Some(name.into()),
            resume: None,
        }
    }

    #[test]
    fn a_claude_bg_command_launches_with_its_name_and_resume() {
        assert_eq!(
            launches("claude --bg -n impl_issue_x-1"),
            [named("impl_issue_x-1")]
        );
        assert_eq!(
            launches("claude --background --name lorem"),
            [named("lorem")]
        );
        assert_eq!(
            launches("claude --name=lorem --bg 'do it'"),
            [named("lorem")]
        );
        assert_eq!(
            launches(r#"claude --bg --name "lorem ipsum" "Lorem prompt.""#),
            [named("lorem ipsum")]
        );
        assert_eq!(
            launches("claude --bg --resume 5e55-0001"),
            [Launch {
                name: None,
                resume: Some("5e55-0001".into())
            }]
        );
        assert_eq!(
            launches("claude -r 5e55-0001 --bg -n x"),
            [Launch {
                name: Some("x".into()),
                resume: Some("5e55-0001".into())
            }]
        );
        assert_eq!(launches("claude --bg"), [Launch::default()]);
    }

    #[test]
    fn the_program_may_be_a_path_or_exe_and_follow_other_commands() {
        assert_eq!(
            launches(r#"& "C:\Users\x\.local\bin\claude.exe" --bg -n a"#),
            [named("a")]
        );
        assert_eq!(
            launches("/home/x/.local/bin/claude --bg -n a"),
            [named("a")]
        );
        assert_eq!(launches(r"C:\x\Claude.exe --bg -n a"), [named("a")]);
        assert_eq!(
            launches("cd /work/x && FOO=1 claude --bg -n a; claude --bg -n b | cat"),
            [named("a"), named("b")]
        );
        assert_eq!(launches("nohup claude --bg -n a &"), [named("a")]);
        assert_eq!(launches("env FOO=1 claude --bg -n a"), [named("a")]);
        assert_eq!(launches("command claude --bg -n a"), [named("a")]);
        assert_eq!(launches("claude.cmd --bg -n a"), [named("a")]);
        assert_eq!(launches(r"C:\x\claude.CMD --bg -n a"), [named("a")]);
        for command in [
            "timeout 600 claude --bg -n a",
            "timeout -s KILL 10m claude --bg -n a",
            "timeout --signal=KILL -k 5 1h claude --bg -n a",
        ] {
            assert_eq!(launches(command), [named("a")], "{command:?}");
        }
        assert_eq!(
            launches("echo start\nclaude \\\n  --bg -n a"),
            [named("a")],
            "a continued line"
        );
    }

    #[test]
    fn claude_in_other_words_strings_comments_and_heredocs_is_no_launch() {
        for command in [
            "claude -n a",
            "claude agents --bg",
            "claude attach abc --bg",
            "myclaude --bg -n a",
            "claude-code --bg -n a",
            "grep 'claude --bg' notes.txt",
            "echo \"claude --bg -n a\"",
            "echo claude --bg -n a",
            "rg -n claude --bg",
            "# claude --bg -n a",
            "ls # claude --bg",
            "which claude",
            "cat <<'EOF'\nclaude --bg -n a\nEOF",
            "cat <<-EOF > x.md\n\tclaude --bg -n a\n\tEOF\necho done",
            "$x = @'\nclaude --bg -n a\n'@",
            "git commit -m \"run claude --bg\"",
            "claude --bgx",
            "claude -- --bg",
            "timeout claude --bg -n a",
            "command -v claude --bg",
            "<# claude --bg -n a #>",
            "<#\nclaude --bg -n a\n#>",
        ] {
            assert_eq!(launches(command), [], "{command:?}");
        }
        assert_eq!(
            launches("cat <<EOF\nclaude --bg -n a\nEOF\nclaude --bg -n b"),
            [named("b")],
            "the command after a heredoc still counts"
        );
        assert_eq!(
            launches("<# lorem\nipsum #> claude --bg -n b"),
            [named("b")],
            "the command after a block comment still counts"
        );
    }

    fn task(task: &str) -> CloudLaunch {
        CloudLaunch {
            name: None,
            task: Some(task.into()),
        }
    }

    #[test]
    fn a_claude_cloud_command_launches_with_its_task_and_name() {
        for command in [
            "claude --cloud 'Lorem ipsum'",
            "claude --remote \"Lorem ipsum\"",
            "claude --cloud='Lorem ipsum'",
            "claude --remote=\"Lorem ipsum\" --output-format json",
            "claude --model opus --cloud 'Lorem ipsum' > out.txt",
            "claude --cloud --output-format json 'Lorem ipsum' 2>&1",
            "claude --cloud --output-format json -- 'Lorem ipsum'",
            "claude -p 'Lorem ipsum' --cloud",
            "claude -p 'Lorem ipsum' --environment ccpool_lorem1 --output-format json",
            "claude --print --environment=ccpool_lorem1 'Lorem ipsum'",
            "claude --environment ccpool_lorem1 --allowedTools Bash Edit -p 'Lorem ipsum'",
            "cd /work/x && FOO=1 timeout 60 claude.exe --cloud 'Lorem ipsum' | cat",
            "out=$(claude --cloud 'Lorem ipsum')",
        ] {
            assert_eq!(
                cloud_launches(command),
                [task("Lorem ipsum")],
                "{command:?}"
            );
        }
        assert_eq!(
            cloud_launches("claude -n lorem --cloud 'Ipsum'; claude --cloud 'Dolor' --name=sit"),
            [
                CloudLaunch {
                    name: Some("lorem".into()),
                    task: Some("Ipsum".into())
                },
                CloudLaunch {
                    name: Some("sit".into()),
                    task: Some("Dolor".into())
                }
            ]
        );
    }

    #[test]
    fn a_task_the_command_does_not_hold_is_unknown() {
        for command in [
            "claude --cloud",
            "claude --cloud ''",
            "claude --cloud > out.txt",
            "claude --cloud --name=",
            "claude --cloud \"$(cat /work/x/task.md)\"",
            "claude --cloud \"$TASK\"",
            "claude --cloud \"`cat task.md`\"",
            "claude -p \"$TASK\" --environment ccpool_lorem1",
        ] {
            assert_eq!(
                cloud_launches(command),
                [CloudLaunch::default()],
                "{command:?}"
            );
        }
    }

    #[test]
    fn a_command_naming_an_existing_cloud_session_is_no_launch() {
        for command in [
            "claude --cloud session_lorem1",
            "claude --cloud=session_lorem1",
            "claude --remote session_lorem1",
            "claude -p 'Lorem ipsum' --cloud session_lorem1",
            "claude -p 'Lorem ipsum' --cloud session_lorem1 --environment ccpool_lorem1",
            "claude --cloud https://claude.ai/code/session_lorem1",
            "claude --cloud 'https://claude.ai/code/session_lorem1?from=cli&m=0'",
            "claude --cloud claude.ai/code/session_lorem1",
            "claude --cloud --output-format json session_lorem1",
            // Which it is depends on what the variable holds.
            "claude -p 'Lorem ipsum' --cloud \"$SESSION\"",
        ] {
            assert_eq!(cloud_launches(command), [], "{command:?}");
        }
        assert_eq!(
            cloud_launches("claude --cloud 'https://claude.ai/code/session_lorem1 is stuck'"),
            [task("https://claude.ai/code/session_lorem1 is stuck")],
            "a task may name a session"
        );
    }

    #[test]
    fn cloud_in_other_words_strings_comments_and_heredocs_is_no_launch() {
        for command in [
            "claude --bg -n a",
            "claude -p 'Lorem ipsum'",
            "claude --environment ccpool_lorem1",
            "claude --remote-control",
            "claude --cloudy 'Lorem'",
            "claude mcp --cloud 'Lorem'",
            "claude -- --cloud 'Lorem'",
            "git push --remote 'Lorem'",
            "echo claude --cloud 'Lorem'",
            "echo \"claude --cloud 'Lorem'\"",
            "grep 'claude --cloud' notes.txt",
            "# claude --cloud 'Lorem'",
            "cat <<'EOF'\nclaude --cloud 'Lorem'\nEOF",
            "$x = @'\nclaude --cloud Lorem\n'@",
            "<# claude --cloud 'Lorem' #>",
        ] {
            assert_eq!(cloud_launches(command), [], "{command:?}");
        }
        assert_eq!(
            launches("claude --cloud 'Lorem'"),
            [],
            "a cloud launch is no background one"
        );
    }
}
