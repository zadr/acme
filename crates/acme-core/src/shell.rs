//! Finds the programs a shell command line would run. No allocation.
//!
//! This is a conservative reader of POSIX `sh` syntax, not a full parser.
//! When it sees syntax it cannot follow (command substitution, unclosed
//! quotes, a word longer than [`MAX_WORD`]), it reports `complex`, and the
//! policy treats the command as unknown.
//!
//! Programs are reported one at a time through a callback, so there is no
//! limit on how many a command has.

use crate::sink::{Buf, Sink};

/// Longest single word, in bytes.
pub const MAX_WORD: usize = crate::path::MAX_PATH;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// True when the command uses syntax we cannot check safely.
    pub complex: bool,
    /// How many programs were reported.
    pub programs: usize,
}

/// Programs that run another program given as an argument.
const WRAPPERS: &[&str] = &[
    "sudo",
    "doas",
    "env",
    "nohup",
    "time",
    "command",
    "exec",
    "nice",
    "xargs",
    "timeout",
    "caffeinate",
    "builtin",
];

const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "!", "{", "}", "in",
];

fn basename(word: &str) -> &str {
    let b = word.as_bytes();
    let mut i = b.len();
    while i > 0 && b.get(i - 1) != Some(&b'/') {
        i -= 1;
    }
    word.get(i..).unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    let b = word.as_bytes();
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c == b'=' {
            return i > 0;
        }
        if !(c.is_ascii_alphanumeric() || c == b'_') {
            return false;
        }
        i += 1;
    }
    false
}

fn is_number_like(word: &str) -> bool {
    word.bytes().all(|c| c.is_ascii_digit() || c == b'.')
}

/// Per-command state: which word is the program.
struct Cmd {
    want_program: bool,
    after_wrapper: bool,
    after_for: bool,
}

impl Cmd {
    fn new() -> Self {
        Cmd {
            want_program: true,
            after_wrapper: false,
            after_for: false,
        }
    }

    /// Handles one finished word. Returns the program name, if this word is one.
    fn word<'w>(&mut self, w: &'w str) -> Option<&'w str> {
        if self.after_for {
            // `for NAME in ...`: NAME is a variable, the rest are data.
            self.after_for = false;
            self.want_program = false;
            return None;
        }
        if !self.want_program {
            if w == "do" || w == "then" || w == "else" {
                self.want_program = true;
            }
            return None;
        }
        if KEYWORDS.contains(&w) {
            if w == "for" || w == "case" {
                self.after_for = true;
            }
            return None;
        }
        if is_assignment(w) {
            return None;
        }
        if self.after_wrapper && (w.starts_with('-') || is_number_like(w)) {
            return None;
        }
        let name = basename(w);
        let wraps = WRAPPERS.contains(&name);
        self.after_wrapper = wraps;
        self.want_program = wraps;
        Some(name)
    }
}

struct State<'f, const N: usize> {
    word: Buf<N>,
    in_word: bool,
    word_too_long: bool,
    skip_next_word: bool,
    cmd: Cmd,
    out: Summary,
    f: &'f mut dyn FnMut(&str),
}

impl<const N: usize> State<'_, N> {
    fn push(&mut self, c: char) {
        self.in_word = true;
        let mut tmp = [0u8; 4];
        if self.word.put(c.encode_utf8(&mut tmp)).is_err() {
            self.word_too_long = true;
            self.out.complex = true;
        }
    }

    fn end_word(&mut self) {
        if self.in_word {
            if self.skip_next_word {
                self.skip_next_word = false;
            } else if !self.word_too_long
                && let Some(p) = self.cmd.word(self.word.as_str())
            {
                self.out.programs += 1;
                (self.f)(p);
            }
        }
        self.word.clear();
        self.in_word = false;
        self.word_too_long = false;
    }

    fn end_command(&mut self) {
        self.end_word();
        self.skip_next_word = false;
        self.cmd = Cmd::new();
    }
}

/// Reports each program in `line` to `f`, in order (duplicates included).
pub fn analyze(line: &str, mut f: impl FnMut(&str)) -> Summary {
    analyze_n::<MAX_WORD>(line, &mut f)
}

/// Same as [`analyze`] with a word buffer of `N` bytes.
pub fn analyze_n<const N: usize>(line: &str, f: &mut dyn FnMut(&str)) -> Summary {
    let mut st = State::<N> {
        word: Buf::new(),
        in_word: false,
        word_too_long: false,
        skip_next_word: false,
        cmd: Cmd::new(),
        out: Summary::default(),
        f,
    };
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                st.in_word = true;
                let mut closed = false;
                for q in chars.by_ref() {
                    if q == '\'' {
                        closed = true;
                        break;
                    }
                    st.push(q);
                }
                if !closed {
                    st.out.complex = true;
                }
            }
            '"' => {
                st.in_word = true;
                let mut closed = false;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            if let Some(n) = chars.next() {
                                st.push(n);
                            }
                        }
                        '`' => st.out.complex = true,
                        '$' if chars.peek() == Some(&'(') => st.out.complex = true,
                        q => st.push(q),
                    }
                }
                if !closed {
                    st.out.complex = true;
                }
            }
            '\\' => {
                st.in_word = true;
                match chars.next() {
                    Some('\n') | None => {}
                    Some(n) => st.push(n),
                }
            }
            '`' => st.out.complex = true,
            '$' if chars.peek() == Some(&'(') => st.out.complex = true,
            '<' | '>' => {
                if chars.peek() == Some(&'(') {
                    st.out.complex = true;
                }
                // `2>&1` style: digits before the operator are part of it.
                if st.in_word && st.word.as_str().bytes().all(|d| d.is_ascii_digit()) {
                    st.word.clear();
                    st.in_word = false;
                }
                st.end_word();
                while let Some('<' | '>' | '&' | '|') = chars.peek() {
                    chars.next();
                }
                // `>&2`: a file descriptor, not a path.
                if chars.peek().is_some_and(|d| d.is_ascii_digit()) {
                    chars.next();
                    continue;
                }
                st.skip_next_word = true;
            }
            ';' | '&' | '|' | '\n' | '(' | ')' => st.end_command(),
            '#' if !st.in_word => {
                // Comment until end of line.
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
                st.end_command();
            }
            c if c.is_whitespace() => st.end_word(),
            c => st.push(c),
        }
    }
    st.end_command();
    st.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    fn progs(s: &str) -> Vec<String> {
        let mut v = Vec::new();
        analyze(s, |p| v.push(p.to_string()));
        v
    }

    fn complex(s: &str) -> bool {
        analyze(s, |_| {}).complex
    }

    #[test]
    fn simple() {
        assert_eq!(progs("ls -la /tmp"), ["ls"]);
        assert_eq!(progs("/bin/rm -rf x"), ["rm"]);
        assert_eq!(progs("FOO=1 BAR=2 make test"), ["make"]);
    }

    #[test]
    fn compound() {
        assert_eq!(
            progs("cd x && cargo build; echo ok | tee log || true &"),
            ["cd", "cargo", "echo", "tee", "true"]
        );
        assert_eq!(progs("(cd a; ls)"), ["cd", "ls"]);
        assert_eq!(progs("if test -f x; then rm x; fi"), ["test", "rm"]);
        assert_eq!(progs("for f in a b; do cat $f; done"), ["cat"]);
    }

    #[test]
    fn wrappers() {
        assert_eq!(progs("sudo rm -rf /"), ["sudo", "rm"]);
        assert_eq!(progs("env A=1 python3 x.py"), ["env", "python3"]);
        assert_eq!(progs("timeout 5 curl x"), ["timeout", "curl"]);
        assert_eq!(progs("find . | xargs -0 rm"), ["find", "xargs", "rm"]);
    }

    #[test]
    fn redirects_and_quotes() {
        assert_eq!(progs("echo hi > out.txt 2>&1"), ["echo"]);
        assert_eq!(progs("cat < in.txt >> rm"), ["cat"]);
        assert_eq!(progs("echo 'a; rm -rf /' \"b && c\""), ["echo"]);
        assert_eq!(progs("echo x # ; rm y"), ["echo"]);
        assert_eq!(progs("r\\m x"), ["rm"]);
    }

    #[test]
    fn complex_syntax() {
        assert!(complex("echo $(rm x)"));
        assert!(complex("echo `rm x`"));
        assert!(complex("echo \"$(rm x)\""));
        assert!(complex("diff <(ls a) <(ls b)"));
        assert!(complex("echo 'unclosed"));
        assert!(!complex("echo $HOME"));
    }

    #[test]
    fn many_programs_and_long_words() {
        let line = "true; ".repeat(1000);
        assert_eq!(analyze(&line, |_| {}).programs, 1000);
        let mut seen = 0;
        let s = analyze_n::<4>("abcdef; ls", &mut |_| seen += 1);
        assert!(s.complex);
        assert_eq!(seen, 1);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(6)]
    fn analyze_never_panics() {
        let bytes: [u8; 4] = kani::any();
        if let Ok(s) = core::str::from_utf8(&bytes) {
            let mut n = 0usize;
            let sum = analyze_n::<8>(s, &mut |_| n += 1);
            assert!(sum.programs == n && n <= 4);
        }
    }
}
