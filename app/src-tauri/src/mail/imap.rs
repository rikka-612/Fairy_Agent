//! The mailbox, read only: IMAP over TLS, `EXAMINE` (read-only select) and
//! `BODY.PEEK` (does not mark anything read). Nothing here can send, move, flag or
//! delete mail.
//!
//! The user gives only an address and an app password; the server is found from the
//! address (a table of common providers, then `imap.<domain>` / `mail.<domain>`).

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Messages fetched in one sync, at most (the rest comes next time).
const MAX_PER_SYNC: usize = 200;
/// Bodies larger than this are fetched as headers only.
const MAX_BODY_BYTES: u32 = 4 * 1024 * 1024;
/// A first sync reads this many days back.
pub const FIRST_DAYS: i64 = 7;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Server {
    pub host: String,
    pub port: u16,
    /// Plain IMAP is only ever used for a server on this machine (tests).
    #[serde(default = "yes")]
    pub tls: bool,
}

fn yes() -> bool {
    true
}

/// Where a provider's IMAP server is, by the address's domain.
pub fn candidates(address: &str) -> Vec<Server> {
    let domain = address.rsplit('@').next().unwrap_or_default().trim().to_ascii_lowercase();
    let known = match domain.as_str() {
        "gmail.com" | "googlemail.com" => Some("imap.gmail.com"),
        "qq.com" | "foxmail.com" | "vip.qq.com" => Some("imap.qq.com"),
        "163.com" => Some("imap.163.com"),
        "126.com" => Some("imap.126.com"),
        "yeah.net" => Some("imap.yeah.net"),
        "188.com" => Some("imap.188.com"),
        "sina.com" | "sina.cn" => Some("imap.sina.com"),
        "sohu.com" => Some("imap.sohu.com"),
        "aliyun.com" => Some("imap.aliyun.com"),
        "139.com" => Some("imap.139.com"),
        "outlook.com" | "hotmail.com" | "live.com" | "msn.com" | "outlook.cn" => Some("outlook.office365.com"),
        "icloud.com" | "me.com" | "mac.com" => Some("imap.mail.me.com"),
        "yahoo.com" | "yahoo.co.jp" => Some("imap.mail.yahoo.com"),
        _ => None,
    };
    let mut v: Vec<Server> = known.map(|h| Server { host: h.into(), port: 993, tls: true }).into_iter().collect();
    if !domain.is_empty() && known.is_none() {
        for prefix in ["imap", "mail", "imap.exmail"] {
            v.push(Server { host: format!("{prefix}.{domain}"), port: 993, tls: true });
        }
    }
    v
}

/// A server typed by the user: "host" or "host:port".
pub fn server_from(text: &str) -> Option<Server> {
    let t = text.trim().trim_start_matches("imaps://").trim_start_matches("imap://").trim_end_matches('/');
    if t.is_empty() || t.contains(char::is_whitespace) {
        return None;
    }
    let (host, port) = match t.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().ok()?),
        None => (t.to_string(), 993),
    };
    let local = host == "127.0.0.1" || host == "localhost";
    Some(Server { tls: !(local && port != 993), host, port })
}

pub enum Stream {
    Tls(native_tls::TlsStream<TcpStream>),
    Plain(TcpStream),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tls(s) => s.read(buf),
            Stream::Plain(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tls(s) => s.write(buf),
            Stream::Plain(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Tls(s) => s.flush(),
            Stream::Plain(s) => s.flush(),
        }
    }
}

pub type Session = super::wire::Session<Stream>;
use super::wire::Result as WireResult;

/// Why connecting failed, in words for the user.
#[derive(Debug, PartialEq)]
pub enum ConnectError {
    /// No server answered (wrong host, offline, blocked).
    Unreachable(String),
    /// The server refused the login (wrong app password, or IMAP not enabled).
    Login(String),
}

impl ConnectError {
    pub fn text(&self) -> String {
        match self {
            ConnectError::Unreachable(e) => format!("连不上邮件服务器（{e}）"),
            ConnectError::Login(e) => format!("服务器拒绝了登录：{e}"),
        }
    }
}

fn open(server: &Server) -> Result<Stream, String> {
    let addr = (server.host.as_str(), server.port)
        .to_socket_addrs()
        .map_err(|e| format!("找不到 {}：{e}", server.host))?
        .next()
        .ok_or_else(|| format!("找不到 {}", server.host))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| format!("{}:{} {e}", server.host, server.port))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(90)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(30)));
    if !server.tls {
        if !addr.ip().is_loopback() {
            return Err("不加密的连接只允许本机".into());
        }
        return Ok(Stream::Plain(tcp));
    }
    let connector = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    connector.connect(&server.host, tcp).map(Stream::Tls).map_err(|e| format!("TLS：{e}"))
}

/// Log in. Sends an IMAP ID first (NetEase refuses to open folders for clients that
/// do not say who they are).
pub fn connect(server: &Server, user: &str, password: &str) -> Result<Session, ConnectError> {
    let stream = open(server).map_err(ConnectError::Unreachable)?;
    let mut s = Session::start(stream).map_err(|e| ConnectError::Unreachable(e.to_string()))?;
    s.login(user, password).map_err(|e| match e {
        super::wire::Error::No(m) => ConnectError::Login(m),
        other => ConnectError::Unreachable(other.to_string()),
    })?;
    s.id();
    Ok(s)
}

/// Try the candidate servers in order; the first that answers decides.
pub fn connect_any(servers: &[Server], user: &str, password: &str) -> Result<(Server, Session), ConnectError> {
    let mut last = ConnectError::Unreachable("没有可试的服务器".into());
    for s in servers {
        match connect(s, user, password) {
            Ok(sess) => return Ok((s.clone(), sess)),
            // The server is right and refused us: no point trying others.
            Err(e @ ConnectError::Login(_)) => return Err(e),
            Err(e) => {
                crate::log!("mail: {}:{} unreachable: {e:?}", s.host, s.port);
                last = e;
            }
        }
    }
    Err(last)
}

/// The folders to read: the inbox, and the sent folder (for its headers only).
pub fn folders(s: &mut Session) -> (String, Option<String>) {
    let names = match s.list() {
        Ok(n) => n,
        Err(e) => {
            crate::log!("mail: LIST failed: {e}");
            return ("INBOX".into(), None);
        }
    };
    let mut sent = None;
    for (attrs, name) in &names {
        if attrs.iter().any(|a| a.eq_ignore_ascii_case("\\Sent")) {
            sent = Some(name.clone());
            break;
        }
    }
    if sent.is_none() {
        const SENT: &[&str] = &["Sent", "Sent Messages", "Sent Items", "Sent Mail", "[Gmail]/Sent Mail", "&XfJT0ZAB-", "已发送"];
        sent = names.iter().map(|n| n.1.clone()).find(|n| SENT.iter().any(|x| n.eq_ignore_ascii_case(x)));
    }
    ("INBOX".into(), sent)
}

/// Where a folder's sync got to.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Cursor {
    pub validity: u32,
    pub last_uid: u32,
}

fn imap_date(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map(|d| d.format("%d-%b-%Y").to_string()).unwrap_or_else(|| "01-Jan-2000".into())
}

/// UIDs in `folder` newer than the cursor (on the first sync: from the last
/// `FIRST_DAYS` days), oldest first, at most `MAX_PER_SYNC`. The cursor is reset when
/// the folder's UIDVALIDITY changed.
fn new_uids(s: &mut Session, folder: &str, cursor: &mut Cursor) -> WireResult<Vec<u32>> {
    let mb = s.examine(folder)?;
    let validity = mb.uid_validity.unwrap_or(0);
    if validity != cursor.validity {
        if cursor.validity != 0 {
            crate::log!("mail: {folder} UIDVALIDITY changed, starting over");
        }
        *cursor = Cursor { validity, last_uid: 0 };
    }
    if mb.exists == 0 {
        return Ok(Vec::new());
    }
    let found = if cursor.last_uid == 0 {
        let since = chrono::Local::now().timestamp() - FIRST_DAYS * 86400;
        s.uid_search(&format!("SINCE {}", imap_date(since)))?
    } else {
        s.uid_search(&format!("UID {}:*", cursor.last_uid + 1))?
    };
    if cursor.last_uid == 0 && found.is_empty() {
        // Nothing recent: start from what arrives next.
        cursor.last_uid = mb.uid_next.unwrap_or(1).saturating_sub(1);
    }
    let mut uids: Vec<u32> = found.into_iter().filter(|&u| u > cursor.last_uid).collect();
    uids.sort_unstable();
    uids.truncate(MAX_PER_SYNC);
    Ok(uids)
}

/// New messages in the inbox: (uid, raw bytes; headers only when very large).
pub fn fetch_new(s: &mut Session, folder: &str, cursor: &mut Cursor) -> WireResult<Vec<FetchedMessage>> {
    let uids = new_uids(s, folder, cursor)?;
    let mut out = Vec::new();
    for chunk in uids.chunks(20) {
        let set = chunk.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let sizes: Vec<(u32, u32)> = s.uid_fetch(&set, "(UID RFC822.SIZE)")?.iter().filter_map(|f| f.uid.map(|u| (u, f.size.unwrap_or(0)))).collect();
        let small: Vec<u32> = sizes.iter().filter(|x| x.1 <= MAX_BODY_BYTES).map(|x| x.0).collect();
        let large: Vec<u32> = sizes.iter().filter(|x| x.1 > MAX_BODY_BYTES).map(|x| x.0).collect();
        for (list, query, headers_only) in [(small, "(UID BODY.PEEK[])", false), (large, "(UID BODY.PEEK[HEADER])", true)] {
            if list.is_empty() {
                continue;
            }
            let set = list.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            for f in s.uid_fetch(&set, query)? {
                let (Some(uid), Some(bytes)) = (f.uid, f.body) else { continue };
                out.push(FetchedMessage { uid, bytes, headers_only });
            }
        }
    }
    out.sort_by_key(|m| m.uid);
    Ok(out)
}

pub struct FetchedMessage {
    pub uid: u32,
    pub bytes: Vec<u8>,
    pub headers_only: bool,
}

/// Leave room for response framing within wire.rs's 8 MiB response limit.
pub(super) const MAX_ATTACHMENT_MESSAGE_BYTES: usize = 7 * 1024 * 1024;

/// Retrieve one indexed copy through the same read-only protocol as sync.
pub(super) fn fetch_attachment_message<S: Read + Write>(
    s: &mut super::wire::Session<S>, folder: &str, uid: u32, validity: Option<u32>,
) -> Result<Vec<u8>, String> {
    let selected = s.examine(folder).map_err(|e| e.to_string())?;
    let current = selected.uid_validity.filter(|v| *v != 0);
    if current.is_none() || validity.is_some_and(|expected| current != Some(expected)) {
        return Err("邮件所在文件夹的编号已变化，无法确认原邮件。".into());
    }
    let uid_set = uid.to_string();
    // Use the returned literal, since RFC822.SIZE can differ from its length.
    // Request one extra byte to distinguish a message at the limit from a prefix.
    let query = format!("(UID BODY.PEEK[]<0.{}>)", MAX_ATTACHMENT_MESSAGE_BYTES + 1);
    let bytes = s.uid_fetch(&uid_set, &query).map_err(|e| e.to_string())?
        .into_iter().filter(|f| f.uid == Some(uid)).find_map(|f| f.body.filter(|bytes| !bytes.is_empty()))
        .ok_or("邮件已移动、删除，或服务器未返回邮件内容。")?;
    if bytes.len() > MAX_ATTACHMENT_MESSAGE_BYTES {
        return Err("原邮件超过 7 MiB，无法在应用内取件。".into());
    }
    Ok(bytes)
}

/// To/Cc addresses of new messages in the sent folder (who the user writes to).
pub fn sent_recipients(s: &mut Session, folder: &str, cursor: &mut Cursor) -> WireResult<Vec<(String, String, i64)>> {
    let first = cursor.last_uid == 0;
    let mut uids = new_uids(s, folder, cursor)?;
    if first {
        // First time: look further back than for the inbox (a few hundred messages).
        let mut all = s.uid_search("ALL")?;
        all.sort_unstable();
        uids = all.into_iter().rev().take(MAX_PER_SYNC).collect();
        uids.sort_unstable();
    }
    let mut out = Vec::new();
    for chunk in uids.chunks(50) {
        let set = chunk.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        for f in s.uid_fetch(&set, "(UID BODY.PEEK[HEADER.FIELDS (TO CC DATE)])")? {
            let Some(h) = f.body else { continue };
            let Some(m) = mail_parser::MessageParser::new().parse_headers(&h) else { continue };
            let date = m.date().map(|d| d.to_timestamp()).unwrap_or(0);
            for list in m.to().iter().chain(m.cc().iter()) {
                for mb in list.mailboxes() {
                    if let Some(a) = mb.address() {
                        out.push((a.trim().to_ascii_lowercase(), super::parse::clean_line(mb.name().unwrap_or_default(), 60), date));
                    }
                }
            }
        }
        cursor.last_uid = cursor.last_uid.max(*chunk.last().unwrap_or(&0));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_found_from_the_address() {
        assert_eq!(candidates("me@qq.com")[0].host, "imap.qq.com");
        assert_eq!(candidates("Me@Gmail.com")[0].host, "imap.gmail.com");
        let lab = candidates("zs@lab.edu.cn");
        assert_eq!(lab[0].host, "imap.lab.edu.cn");
        assert_eq!(lab.len(), 3);
        assert_eq!(server_from("mail.x.com:143"), Some(Server { host: "mail.x.com".into(), port: 143, tls: true }));
        assert_eq!(server_from("127.0.0.1:1143").map(|s| s.tls), Some(false));
        assert_eq!(server_from("bad host"), None);
    }
}
