//! A minimal IMAP4rev1 client for the few read-only commands the mail reader uses:
//! LOGIN, ID, LIST, EXAMINE, UID SEARCH, UID FETCH, LOGOUT.
//!
//! Written here rather than taken from a crate because it must never panic (release
//! builds abort on panic) and must stay in step with the server whatever it sends:
//! responses it does not understand are skipped, never fatal. It cannot send
//! anything that changes the mailbox: there is no code for STORE, COPY, MOVE,
//! EXPUNGE, APPEND or SELECT.

use std::io::{BufRead, BufReader, Read, Write};

/// One response line with its literals taken out: `{n}` blocks become `\0<index>\0`
/// placeholders in `text`, their bytes in `literals`.
#[derive(Debug, Default, Clone)]
pub struct Line {
    pub text: String,
    pub literals: Vec<Vec<u8>>,
}

#[derive(Debug)]
pub enum Error {
    Io(String),
    /// The server answered NO (or BAD) to a command.
    No(String),
    /// The server closed the connection (BYE) or said something unreadable.
    Protocol(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "网络：{e}"),
            Error::No(e) => write!(f, "{e}"),
            Error::Protocol(e) => write!(f, "协议：{e}"),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// A response larger than this (all literals together) is read and dropped.
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

pub struct Session<S: Read + Write> {
    io: BufReader<S>,
    tag: u32,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Mailbox {
    pub exists: u32,
    pub uid_next: Option<u32>,
    pub uid_validity: Option<u32>,
}

#[derive(Debug, Default, Clone)]
pub struct Fetch {
    pub uid: Option<u32>,
    pub size: Option<u32>,
    /// The first BODY[...] section returned.
    pub body: Option<Vec<u8>>,
}

/// A string argument: quoted when it is plain ASCII, a literal otherwise.
fn needs_literal(s: &str) -> bool {
    s.bytes().any(|b| !(0x20..0x7f).contains(&b))
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl<S: Read + Write> Session<S> {
    /// Read the greeting. (Not logged in yet.)
    pub fn start(stream: S) -> Result<Self> {
        let mut s = Self { io: BufReader::new(stream), tag: 0 };
        let greeting = s.read_line()?;
        let t = greeting.text.to_ascii_uppercase();
        if !(t.starts_with("* OK") || t.starts_with("* PREAUTH")) {
            return Err(Error::Protocol(format!("unexpected greeting: {}", greeting.text.chars().take(80).collect::<String>())));
        }
        Ok(s)
    }

    /// Read one response line, with any literals it carries.
    fn read_line(&mut self) -> Result<Line> {
        let mut line = Line::default();
        let mut total = 0usize;
        loop {
            let mut buf = Vec::new();
            let n = self.io.read_until(b'\n', &mut buf)?;
            if n == 0 {
                return Err(Error::Protocol("connection closed".into()));
            }
            total += n;
            let chunk = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
            // A literal announcement ends the chunk: "{123}" (or "{123+}").
            let literal = chunk
                .strip_suffix('}')
                .and_then(|c| c.rfind('{').map(|i| (i, &c[i + 1..])))
                .and_then(|(i, n)| n.trim_end_matches('+').parse::<usize>().ok().map(|n| (i, n)));
            match literal {
                Some((i, size)) => {
                    line.text.push_str(&chunk[..i]);
                    total += size;
                    if total > MAX_RESPONSE {
                        std::io::copy(&mut (&mut self.io).take(size as u64), &mut std::io::sink())?;
                        line.text.push_str("NIL");
                        continue;
                    }
                    let mut data = vec![0u8; size];
                    self.io.read_exact(&mut data)?;
                    line.text.push_str(&format!("\0{}\0", line.literals.len()));
                    line.literals.push(data);
                }
                None => {
                    line.text.push_str(&chunk);
                    return Ok(line);
                }
            }
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let w = self.io.get_mut();
        w.write_all(bytes)?;
        w.flush()?;
        Ok(())
    }

    /// Run a command; `args` are appended as atoms, except those marked as strings
    /// (`(text, true)`), which are quoted or sent as literals. Returns the untagged
    /// responses that came before the tagged OK.
    pub fn run(&mut self, command: &str, args: &[(&str, bool)]) -> Result<Vec<Line>> {
        self.tag += 1;
        let tag = format!("r{}", self.tag);
        let mut out = format!("{tag} {command}");
        for (arg, is_string) in args {
            out.push(' ');
            if !is_string {
                out.push_str(arg);
            } else if needs_literal(arg) {
                // Synchronizing literal: announce, wait for "+", then send the bytes.
                out.push_str(&format!("{{{}}}\r\n", arg.len()));
                self.write(out.as_bytes())?;
                out.clear();
                loop {
                    let l = self.read_line()?;
                    if l.text.starts_with('+') {
                        break;
                    }
                    if l.text.starts_with(&tag) {
                        return Err(Error::No(l.text[tag.len()..].trim().to_string()));
                    }
                }
                out.push_str(arg);
            } else {
                out.push_str(&quote(arg));
            }
        }
        out.push_str("\r\n");
        self.write(out.as_bytes())?;
        let mut untagged = Vec::new();
        loop {
            let l = self.read_line()?;
            if let Some(rest) = l.text.strip_prefix(&format!("{tag} ")) {
                let up = rest.to_ascii_uppercase();
                if up.starts_with("OK") {
                    return Ok(untagged);
                }
                return Err(Error::No(rest.trim().chars().take(200).collect()));
            }
            if l.text.to_ascii_uppercase().starts_with("* BYE") {
                return Err(Error::Protocol(l.text.chars().take(200).collect()));
            }
            // Anything else (untagged data, continuation requests we did not ask for,
            // responses to other tags): kept or ignored, never fatal.
            if l.text.starts_with('*') {
                untagged.push(l);
            }
        }
    }

    pub fn login(&mut self, user: &str, password: &str) -> Result<()> {
        self.run("LOGIN", &[(user, true), (password, true)]).map(|_| ())
    }

    /// Say who we are (NetEase refuses to open folders otherwise). Failure is fine.
    pub fn id(&mut self) {
        let _ = self.run("ID (\"name\" \"RikkaAgent\" \"version\" \"0.1\" \"vendor\" \"RikkaAgent\")", &[]);
    }

    /// All folders: (attributes, raw name as the server spells it).
    pub fn list(&mut self) -> Result<Vec<(Vec<String>, String)>> {
        let lines = self.run("LIST", &[("", true), ("*", false)])?;
        Ok(lines
            .iter()
            .filter_map(|l| {
                let rest = l.text.strip_prefix("* ")?;
                if !rest.to_ascii_uppercase().starts_with("LIST ") {
                    return None;
                }
                let toks = tokens(&rest[5..], &l.literals);
                let attrs = match toks.first()? {
                    Tok::List(a) => a.iter().filter_map(|t| t.text()).collect(),
                    _ => Vec::new(),
                };
                let name = toks.get(2)?.text()?;
                Some((attrs, name))
            })
            .collect())
    }

    /// Open a folder read-only.
    pub fn examine(&mut self, folder: &str) -> Result<Mailbox> {
        let lines = self.run("EXAMINE", &[(folder, true)])?;
        let mut mb = Mailbox::default();
        for l in &lines {
            let t = l.text.to_ascii_uppercase();
            let words: Vec<&str> = t.split_whitespace().collect();
            if words.len() >= 3 && words[2] == "EXISTS" {
                mb.exists = words[1].parse().unwrap_or(0);
            }
            for (key, slot) in [("[UIDNEXT ", &mut mb.uid_next), ("[UIDVALIDITY ", &mut mb.uid_validity)] {
                if let Some(i) = t.find(key) {
                    *slot = t[i + key.len()..].split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok());
                }
            }
        }
        Ok(mb)
    }

    /// UID SEARCH with a criteria string written by this module (never user text).
    pub fn uid_search(&mut self, criteria: &str) -> Result<Vec<u32>> {
        let lines = self.run(&format!("UID SEARCH {criteria}"), &[])?;
        let mut out = Vec::new();
        for l in &lines {
            if let Some(rest) = l.text.strip_prefix("* SEARCH").or_else(|| l.text.strip_prefix("* search")) {
                out.extend(rest.split_whitespace().filter_map(|n| n.parse::<u32>().ok()));
            }
        }
        Ok(out)
    }

    /// UID FETCH `set` (e.g. "1,2,5") with `items` (e.g. "(UID BODY.PEEK[])").
    pub fn uid_fetch(&mut self, set: &str, items: &str) -> Result<Vec<Fetch>> {
        let lines = self.run(&format!("UID FETCH {set} {items}"), &[])?;
        let mut out = Vec::new();
        for l in &lines {
            let words: Vec<&str> = l.text.splitn(4, ' ').collect();
            if words.len() < 4 || !words[2].eq_ignore_ascii_case("FETCH") {
                continue;
            }
            let toks = tokens(words[3], &l.literals);
            let Some(Tok::List(items)) = toks.into_iter().next() else { continue };
            let mut f = Fetch::default();
            let mut it = items.into_iter();
            while let Some(key) = it.next() {
                let Some(k) = key.text() else { continue };
                let v = it.next();
                let ku = k.to_ascii_uppercase();
                if ku == "UID" {
                    f.uid = v.and_then(|v| v.text()).and_then(|n| n.parse().ok());
                } else if ku == "RFC822.SIZE" {
                    f.size = v.and_then(|v| v.text()).and_then(|n| n.parse().ok());
                } else if ku.starts_with("BODY[") || ku.starts_with("RFC822") {
                    if f.body.is_none() {
                        f.body = v.and_then(|v| v.bytes());
                    }
                }
            }
            out.push(f);
        }
        Ok(out)
    }

    pub fn logout(&mut self) {
        let _ = self.run("LOGOUT", &[]);
    }
}

/// A token of a response: an atom or number, a string (quoted or literal), NIL, or a
/// parenthesized list.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Atom(String),
    Str(Vec<u8>),
    Nil,
    List(Vec<Tok>),
}

impl Tok {
    fn text(&self) -> Option<String> {
        match self {
            Tok::Atom(a) => Some(a.clone()),
            Tok::Str(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    }
    fn bytes(self) -> Option<Vec<u8>> {
        match self {
            Tok::Str(b) => Some(b),
            Tok::Atom(a) => Some(a.into_bytes()),
            _ => None,
        }
    }
}

/// Tokenize a response (literal placeholders resolve to their bytes). Brackets keep
/// section specs like `BODY[HEADER.FIELDS (TO CC)]` together as one atom.
pub fn tokens(text: &str, literals: &[Vec<u8>]) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut stack: Vec<Vec<Tok>> = vec![Vec::new()];
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => i += 1,
            '(' => {
                stack.push(Vec::new());
                i += 1;
            }
            ')' => {
                if stack.len() > 1 {
                    let l = stack.pop().unwrap_or_default();
                    if let Some(top) = stack.last_mut() {
                        top.push(Tok::List(l));
                    }
                }
                i += 1;
            }
            '"' => {
                let mut s = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    s.push(chars[i]);
                    i += 1;
                }
                i += 1;
                if let Some(top) = stack.last_mut() {
                    top.push(Tok::Str(s.into_bytes()));
                }
            }
            '\0' => {
                let end = chars[i + 1..].iter().position(|&c| c == '\0').map(|p| i + 1 + p).unwrap_or(chars.len());
                let idx: usize = chars[i + 1..end].iter().collect::<String>().parse().unwrap_or(usize::MAX);
                if let Some(top) = stack.last_mut() {
                    top.push(literals.get(idx).cloned().map(Tok::Str).unwrap_or(Tok::Nil));
                }
                i = end + 1;
            }
            _ => {
                let mut s = String::new();
                let mut depth = 0;
                while i < chars.len() {
                    let c = chars[i];
                    if depth == 0 && (c == ' ' || c == '(' || c == ')' || c == '"' || c == '\0') {
                        break;
                    }
                    if c == '[' {
                        depth += 1;
                    } else if c == ']' && depth > 0 {
                        depth -= 1;
                    }
                    s.push(c);
                    i += 1;
                }
                if let Some(top) = stack.last_mut() {
                    top.push(if s.eq_ignore_ascii_case("NIL") { Tok::Nil } else { Tok::Atom(s) });
                }
            }
        }
    }
    while stack.len() > 1 {
        let l = stack.pop().unwrap_or_default();
        if let Some(top) = stack.last_mut() {
            top.push(Tok::List(l));
        }
    }
    stack.pop().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A scripted server: reads go to `input`, writes are kept.
    struct Script {
        input: Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }
    impl Read for Script {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(b)
        }
    }
    impl Write for Script {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.sent.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn session(server: &str) -> Session<Script> {
        Session::start(Script { input: Cursor::new(server.as_bytes().to_vec()), sent: Vec::new() }).unwrap()
    }

    #[test]
    fn unknown_responses_do_not_break_the_session() {
        let mut s = session(
            "* OK hi\r\n\
             * ID (\"name\" \"Coremail\" \"vendor\" {8}\r\nNetEase!)\r\nr1 OK ID done\r\n\
             * FANCY-EXTENSION (whatever)\r\n* 3 EXISTS\r\n* OK [UIDVALIDITY 9] x\r\n* OK [UIDNEXT 12] x\r\nr2 OK [READ-ONLY] done\r\n\
             r99 OK stray\r\n* SEARCH 10 11\r\nr3 OK done\r\n",
        );
        s.id();
        let mb = s.examine("INBOX").unwrap();
        assert_eq!((mb.exists, mb.uid_validity, mb.uid_next), (3, Some(9), Some(12)));
        assert_eq!(s.uid_search("UID 10:*").unwrap(), vec![10, 11]);
        let sent = String::from_utf8(s.io.get_ref().sent.clone()).unwrap();
        assert!(sent.contains("r2 EXAMINE \"INBOX\"\r\n"), "{sent}");
    }

    #[test]
    fn fetch_reads_literals_and_sections() {
        let body = "Subject: hi\r\n\r\n(not a list) {5}\r\n";
        let mut s = session(&format!(
            "* OK hi\r\n* 1 FETCH (UID 7 RFC822.SIZE 99 BODY[] {{{}}}\r\n{body})\r\n\
             * 2 FETCH (FLAGS (\\Seen) UID 8 BODY[HEADER.FIELDS (TO CC)] {{4}}\r\nTo: )\r\nr1 OK done\r\n",
            body.len()
        ));
        let f = s.uid_fetch("7,8", "(UID BODY.PEEK[])").unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].uid, f[0].size), (Some(7), Some(99)));
        assert_eq!(f[0].body.as_deref(), Some(body.as_bytes()));
        assert_eq!(f[1].uid, Some(8));
        assert_eq!(f[1].body.as_deref(), Some(&b"To: "[..]));
    }

    #[test]
    fn attachment_download_checks_uid_validity_and_requests_a_bounded_peek() {
        use crate::mail::imap::{fetch_attachment_message, MAX_ATTACHMENT_MESSAGE_BYTES};

        let selected = "* OK hi\r\n* OK [UIDVALIDITY 9] x\r\nr1 OK [READ-ONLY] done\r\n";
        let mut stale = session(selected);
        assert!(fetch_attachment_message(&mut stale, "INBOX", 7, Some(8)).is_err());
        assert!(!String::from_utf8_lossy(&stale.io.get_ref().sent).contains("FETCH"));

        let mut current = session(&format!(
            "{selected}* 1 FETCH (UID 8 BODY[]<0> {{5}}\r\nother)\r\n\
             * 2 FETCH (UID 7 RFC822.SIZE 50)\r\n* 2 FETCH (UID 7 BODY[]<0> {{4}}\r\nbody)\r\nr2 OK data\r\n"
        ));
        assert_eq!(fetch_attachment_message(&mut current, "INBOX", 7, Some(9)).unwrap(), b"body");
        let sent = String::from_utf8_lossy(&current.io.get_ref().sent);
        assert!(sent.contains(&format!("UID FETCH 7 (UID BODY.PEEK[]<0.{}>)", MAX_ATTACHMENT_MESSAGE_BYTES + 1)));
        assert!(!sent.contains("RFC822.SIZE"));

        let mut empty = session(&format!("{selected}* 1 FETCH (UID 7 BODY[]<0> {{0}}\r\n)\r\nr2 OK data\r\n"));
        assert!(fetch_attachment_message(&mut empty, "INBOX", 7, None).is_err());

        let body = "a".repeat(MAX_ATTACHMENT_MESSAGE_BYTES + 1);
        let mut oversized = session(&format!(
            "{selected}* 1 FETCH (UID 7 BODY[]<0> {{{}}}\r\n{body})\r\nr2 OK data\r\n",
            body.len()
        ));
        assert!(fetch_attachment_message(&mut oversized, "INBOX", 7, None).unwrap_err().contains("7 MiB"));
    }

    #[test]
    fn list_and_login_quote_properly() {
        let mut s = session(
            "* OK hi\r\nr1 OK in\r\n\
             * LIST (\\HasNoChildren \\Sent) \"/\" \"&XfJT0ZAB-\"\r\n* LIST () \"/\" INBOX\r\nr2 OK done\r\n\
             + go ahead\r\nr3 NO [AUTHENTICATIONFAILED] bad\r\n",
        );
        s.login("me@x.com", "pa\"ss\\word").unwrap();
        let l = s.list().unwrap();
        assert_eq!(l[0], (vec!["\\HasNoChildren".to_string(), "\\Sent".to_string()], "&XfJT0ZAB-".to_string()));
        assert_eq!(l[1].1, "INBOX");
        // A non-ASCII password goes as a literal; the refusal comes back as an error.
        assert!(matches!(s.login("me@x.com", "密码"), Err(Error::No(_))));
        let sent = String::from_utf8(s.io.get_ref().sent.clone()).unwrap();
        assert!(sent.contains("r1 LOGIN \"me@x.com\" \"pa\\\"ss\\\\word\"\r\n"), "{sent}");
        assert!(sent.contains("r3 LOGIN \"me@x.com\" {6}\r\n密码\r\n"), "{sent}");
    }

    #[test]
    fn a_closed_connection_is_an_error_not_a_panic() {
        let mut s = session("* OK hi\r\n* 1 FETCH (UID 1 BODY[] {100}\r\nshort");
        assert!(s.uid_fetch("1", "(UID BODY.PEEK[])").is_err());
        assert!(Session::start(Script { input: Cursor::new(b"garbage\r\n".to_vec()), sent: Vec::new() }).is_err());
    }
}
