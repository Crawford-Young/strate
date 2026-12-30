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

/// Programs that print nothing, beside those [`Simple::is_silent`] reads
/// the arguments of.
const SILENT: &[&str] = &["cd", "mkdir", "sleep", "true"];

/// `head` and `tail` options that take a value as the next word.
const LINES_VALUED: &[&str] = &["-n", "-c", "--lines", "--bytes"];

/// `timeout` options that take a value as the next word.
const TIMEOUT_VALUED: &[&str] = &["-s", "-k", "--signal", "--kill-after"];

/// Every background launch in `command`, in order: each simple command
/// whose program is `claude`, `claude.exe` or `claude.cmd` (bare, or a
/// path ending in one, quoted or not) with a `--bg` or `--background` flag,
/// after any environment assignments and `nohup`, `exec`, `env`, `command`
/// or `timeout [options] <duration>`. Arguments after `--` are not flags.
/// Text in quotes, comments (`#`, PowerShell `<# … #>`) and heredoc or
/// here-string bodies is never a command; an unquoted `$( … )` is read as
/// one. A heuristic: a launch after a shell keyword (`for … do`, `if`,
/// `time`), in a `$( … )` inside double quotes, behind `env` or `command`
/// options, or through `xargs`, `cmd /c` or `Start-Process` is not seen.
pub fn launches(command: &str) -> Vec<Launch> {
    Shell::read(command)
        .commands
        .iter()
        .filter_map(|c| launch(&c.words))
        .collect()
}

/// Every cloud launch in `command`, in order, its commands read as
/// [`launches`] reads them, with the same ones not seen: `--cloud` (or
/// `--remote`, its older name), or
/// `-p` with `--environment <id>`. One whose `--cloud` names a session (its
/// id or its claude.ai/code page) reaches an existing session, so it is no
/// launch; nor is `-p` with a `--cloud` only the shell knows the value of.
pub fn cloud_launches(command: &str) -> Vec<CloudLaunch> {
    Shell::read(command)
        .commands
        .iter()
        .filter_map(Simple::cloud_launch)
        .collect()
}

/// Whether only the cloud launches of `command` can have printed what it
/// did: each of its commands is one, its stdout not sent to a file, or is
/// silent.
pub(crate) fn only_cloud_launches_print(command: &str) -> bool {
    Shell::read(command)
        .commands
        .iter()
        .all(|c| match c.cloud_launch() {
            Some(_) => !c.stdout_to_file,
            None => c.is_silent(),
        })
}

/// Whether `command` runs any of its commands in the background (`&`), so
/// what they print comes in no known order.
pub(crate) fn runs_side_by_side(command: &str) -> bool {
    Shell::read(command).background
}

/// The cloud launch `claude` with `args` makes, if any.
fn cloud_launch(args: &[String]) -> Option<CloudLaunch> {
    let mut name = None;
    let (mut cloud, mut print, mut environment) = (false, false, false);
    // The words that may be the task, by what they follow.
    let (mut of_cloud, mut of_print, mut bare) = (None, None, None);
    let mut at = args.iter().map(String::as_str).peekable();
    while let Some(arg) = at.next() {
        if arg == "--" {
            bare = bare.or(at.next());
            break;
        }
        if !is_flag(arg) {
            bare = bare.or(Some(arg));
            continue;
        }
        let (flag, joined) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        let value = joined.or_else(|| at.next_if(|w| !is_flag(w)));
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

/// Whether `word` is an option: `-x`, `--name` or `--name=some value`, not
/// text that starts with a dash (`- fix a`).
fn is_flag(word: &str) -> bool {
    let name = word.split_once('=').map_or(word, |(name, _)| name);
    name.starts_with('-') && !name.contains(char::is_whitespace)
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

/// One simple command: its words with their quotes removed, but its
/// redirects and their targets.
#[derive(Debug, Default)]
struct Simple {
    words: Vec<String>,
    /// Its stdout goes to a file (`> f`, `&> f`), not to the result.
    stdout_to_file: bool,
    /// Its stdin is the output of the command before it (`|`), not a file
    /// or text given with `<`.
    piped: bool,
}

impl Simple {
    /// Whether it prints nothing to its stdout but what a pipe gives it.
    fn is_silent(&self) -> bool {
        let words = &self.words;
        if words.iter().all(|w| is_assignment(w)) {
            return true;
        }
        let Some(at) = program_at(words) else {
            return false;
        };
        let mut args = words[at + 1..].iter().map(String::as_str);
        match words[at].as_str() {
            // Alone, or with `-p`, they list the variables.
            "export" | "set" => args.next().is_some_and(|w| w != "-p"),
            // What it names, it writes.
            "tee" => self.piped,
            // What they name, they print.
            "cat" => self.piped && args.all(|w| w != "-" && is_flag(w)),
            "head" | "tail" => {
                while let Some(arg) = args.next() {
                    if LINES_VALUED.contains(&arg) {
                        args.next();
                    } else if arg == "-" || !is_flag(arg) {
                        return false;
                    }
                }
                self.piped
            }
            program => SILENT.contains(&program),
        }
    }

    fn cloud_launch(&self) -> Option<CloudLaunch> {
        cloud_launch(claude_args(&self.words)?)
    }
}

/// The redirect whose target is the next word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Redirect {
    /// The target tells no more.
    Known,
    /// `>&`: stdout goes to a file unless the target is a descriptor.
    StdoutTo,
}

/// A shell command as it is read, then its simple commands.
#[derive(Debug, Default)]
struct Shell {
    commands: Vec<Simple>,
    /// One of them runs in the background: a `&` after it.
    background: bool,
    /// The word being read.
    word: Option<String>,
    redirect: Option<Redirect>,
}

impl Shell {
    /// `command` split into simple commands. `;`, `&`, `|`, `(`, `)` and
    /// newlines separate them; `#` at a word's start comments to the line's
    /// end, and `<#` to the next `#>` (PowerShell's block comment); an
    /// unquoted redirect (`2>&1`, `> f`, `&> f`, `<<< x`) goes with its
    /// target; a heredoc's body (`<<EOF` up to its `EOF` line) and a
    /// PowerShell here-string (`@'` up to `'@`) are skipped. Bash quoting,
    /// except that an unquoted backslash escapes only whitespace, a quote, a
    /// separator or an angle bracket, so a Windows path keeps its
    /// backslashes.
    fn read(command: &str) -> Self {
        let chars: Vec<char> = command.chars().collect();
        let mut out = Self {
            commands: vec![Simple::default()],
            ..Self::default()
        };
        let mut heredocs: Vec<String> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            match c {
                '\'' => {
                    let w = out.word.get_or_insert_with(String::new);
                    i += 1;
                    while i < chars.len() && chars[i] != '\'' {
                        w.push(chars[i]);
                        i += 1;
                    }
                }
                '"' => {
                    let w = out.word.get_or_insert_with(String::new);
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
                    Some(&n) if n.is_whitespace() || "'\";&|()#<>".contains(n) => {
                        out.push(n);
                        i += 1;
                    }
                    _ => out.push(c),
                },
                '#' if out.word.is_none() => {
                    while i + 1 < chars.len() && chars[i + 1] != '\n' {
                        i += 1;
                    }
                }
                '<' if out.word.is_none() && chars.get(i + 1) == Some(&'#') => {
                    i += 2;
                    while i < chars.len() && !(chars[i] == '#' && chars.get(i + 1) == Some(&'>')) {
                        i += 1;
                    }
                    i += 1;
                }
                '@' if out.word.is_none() && matches!(chars.get(i + 1), Some('\'' | '"')) => {
                    let close = [chars[i + 1], '@'];
                    i += 2;
                    while i < chars.len()
                        && !(chars[i] == '\n' && chars.get(i + 1..i + 3) == Some(&close[..]))
                    {
                        i += 1;
                    }
                    i += 2;
                    out.word = Some(String::new());
                }
                '<' if chars.get(i + 1) == Some(&'<') && chars.get(i + 2) != Some(&'<') => {
                    out.descriptor(&chars[..i]);
                    out.end_word();
                    out.current().piped = false;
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
                '<' | '>' => {
                    i = out.start_redirect(&chars, i);
                    continue;
                }
                '&' if chars.get(i + 1) == Some(&'>') => {
                    i = out.start_redirect(&chars, i);
                    continue;
                }
                '\n' => {
                    out.end_command();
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
                '&' | '|' if chars.get(i + 1) == Some(&c) => {
                    out.end_command();
                    i += 1;
                }
                '|' => {
                    out.end_command();
                    out.current().piped = true;
                    // `|&` pipes stderr too.
                    i += usize::from(chars.get(i + 1) == Some(&'&'));
                }
                '&' => {
                    // With no command before it, PowerShell's call operator.
                    let before = chars[..i].iter().rev().find(|c| !matches!(c, ' ' | '\t'));
                    out.background |= before.is_some_and(|c| !"\n;&|({=".contains(*c));
                    out.end_command();
                }
                ';' | '(' | ')' => out.end_command(),
                c if c.is_whitespace() => out.end_word(),
                c => out.push(c),
            }
            i += 1;
        }
        out.end_command();
        out.commands.retain(|c| !c.words.is_empty());
        out
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }

    fn current(&mut self) -> &mut Simple {
        self.commands.last_mut().expect("a command")
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        match self.redirect.take() {
            None => self.current().words.push(word),
            Some(Redirect::Known) => {}
            Some(Redirect::StdoutTo) => {
                self.current().stdout_to_file |=
                    word != "-" && !word.chars().all(|c| c.is_ascii_digit());
            }
        }
    }

    /// Ends the command, unless it has not begun: one after `|` may start on
    /// the next line.
    fn end_command(&mut self) {
        self.end_word();
        self.redirect = None;
        let current = self.current();
        if !current.words.is_empty() || current.stdout_to_file {
            self.commands.push(Simple::default());
        }
    }

    /// Takes the word a redirect comes right after, when it is its
    /// descriptor: unquoted digits, or PowerShell's `*` (every stream).
    /// `read` is the command up to the redirect.
    fn descriptor(&mut self, read: &[char]) -> Option<String> {
        self.word.take_if(|w| {
            let unquoted = read.ends_with(&w.chars().collect::<Vec<_>>());
            unquoted && (w == "*" || !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()))
        })
    }

    /// Reads the redirect at `chars[at]` (`>`, `<`, or the `&` of `&>`), but
    /// not its target, and returns where it ends.
    fn start_redirect(&mut self, chars: &[char], mut at: usize) -> usize {
        let both = chars[at] == '&';
        let of_stdout = both
            || self
                .descriptor(&chars[..at])
                .is_none_or(|d| d == "1" || d == "*");
        self.end_word();
        at += usize::from(both);
        let input = chars[at] == '<';
        at += 1;
        let next = chars.get(at);
        let to_descriptor = next == Some(&'&');
        at += match next {
            // A here-string: the heredoc's `<<` is read before.
            Some('<') if input => 2,
            Some('>' | '&') => 1,
            Some('|') if !input => 1,
            _ => 0,
        };
        let stdout = of_stdout && !input;
        let current = self.current();
        current.stdout_to_file |= stdout && !to_descriptor;
        current.piped &= !input;
        self.redirect = Some(if stdout && to_descriptor {
            Redirect::StdoutTo
        } else {
            Redirect::Known
        });
        at
    }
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
    fn a_quoted_angle_bracket_is_text_and_a_redirect_is_skipped_with_its_target() {
        for command in [
            "claude -p \"<task>Fix it</task>\" --environment e1",
            "claude --cloud '<task>Fix it</task>'",
            r"claude --cloud \<task\>Fix\ it\</task\>",
            "claude 2>/dev/null --cloud '<task>Fix it</task>'",
            "claude > out.txt --cloud '<task>Fix it</task>' 2>&1",
            "claude --cloud 2> 'err file.txt' '<task>Fix it</task>'",
            "claude &> out.txt --cloud '<task>Fix it</task>'",
            "claude &>>out.txt --cloud '<task>Fix it</task>'",
            "claude >& out.txt --cloud '<task>Fix it</task>'",
            "claude >| out.txt --cloud '<task>Fix it</task>'",
            "claude *>&1 --cloud '<task>Fix it</task>'",
            "claude < in.txt --cloud '<task>Fix it</task>'",
            "claude <<< 'lorem' --cloud '<task>Fix it</task>'",
            "claude 0<<EOF --cloud '<task>Fix it</task>'\nlorem\nEOF",
        ] {
            assert_eq!(
                cloud_launches(command),
                [task("<task>Fix it</task>")],
                "{command:?}"
            );
        }
        let both = CloudLaunch {
            name: Some("lorem".into()),
            task: Some("> quoted".into()),
        };
        for command in [
            "claude --cloud \"> quoted\" -n lorem",
            "claude --cloud '> quoted' 2>&1 -n lorem",
        ] {
            assert_eq!(cloud_launches(command), std::slice::from_ref(&both));
        }
        assert_eq!(
            cloud_launches("claude --cloud '2'>out.txt"),
            [task("2")],
            "a quoted number is no descriptor"
        );
        assert_eq!(launches("claude 2>&1 --bg > out.txt -n a"), [named("a")]);
        assert_eq!(launches("echo x > claude --bg"), []);
    }

    #[test]
    fn a_task_that_starts_with_a_dash_is_no_flag() {
        for text in ["- fix a\n- fix b", "--lorem ipsum=1", "-p is broken"] {
            for command in [
                format!("claude --cloud '{text}'"),
                format!("claude -p '{text}' --environment ccpool_lorem1"),
                format!("claude --cloud --output-format json '{text}'"),
            ] {
                assert_eq!(cloud_launches(&command), [task(text)], "{command:?}");
            }
        }
        assert_eq!(
            cloud_launches("claude --cloud 'Lorem' '--name=sit amet'"),
            [CloudLaunch {
                name: Some("sit amet".into()),
                task: Some("Lorem".into())
            }]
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
