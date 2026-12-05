"""Helpers for writing simulated mailboxes (scenarios/*.py)."""
import base64, hashlib, os, time
from email.utils import formatdate

NOW = time.time()

def enc(s):
    return "=?UTF-8?B?" + base64.b64encode(s.encode()).decode() + "?=" if any(ord(c) > 127 for c in s) else s

def day(d, hm="00:00"):
    """Local "YYYY-MM-DD HH:MM", d days from now."""
    return time.strftime("%Y-%m-%d", time.localtime(NOW + d * 86400)) + " " + hm

def ics_dt(d, hm):
    return time.strftime("%Y%m%d", time.localtime(NOW + d * 86400)) + "T" + hm.replace(":", "") + "00"

def md(d):
    t = time.localtime(NOW + d * 86400)
    return f"{t.tm_mon}月{t.tm_mday}日"

def en(d):
    return time.strftime("%B %-d", time.localtime(NOW + d * 86400))

def weekday_en(d):
    return time.strftime("%A", time.localtime(NOW + d * 86400))

def mail_id(account, mid):
    """The app's account-scoped id for a message."""
    account_hash = hashlib.sha256(account.strip().lower().encode()).hexdigest()[:24]
    message_hash = hashlib.sha256(mid.encode()).hexdigest()[:24]
    return f"{account_hash}:{message_hash}"

BULK = "List-Unsubscribe: <https://unsub.example/x>\r\nList-Id: <news.list>\r\n"

def msg(to, n, frm_name, frm, subject, body, *, verified=True, html=False, ics=None, headers="", reply_to=None, ago_h=1, dkim_domain=None, attach=None):
    """A raw message and its Message-ID."""
    dom = dkim_domain or frm.split("@")[1]
    mid = f"sim-{n}@{dom}"
    if verified:
        auth = f"Authentication-Results: mx.sim.test; dkim=pass header.d={dom}; spf=pass smtp.mailfrom={dom}; dmarc=pass header.from={dom}\r\n"
    else:
        auth = f"Authentication-Results: mx.sim.test; dkim=none; spf=softfail smtp.mailfrom={dom}; dmarc=fail\r\n"
    h = "Received: by mx.sim.test\r\n" + auth + f"Received: from relay.{dom} by mx.sim.test\r\n"
    h += f"From: {enc(frm_name)} <{frm}>\r\nTo: {to}\r\nSubject: {enc(subject)}\r\nMessage-ID: <{mid}>\r\n"
    h += f"Date: {formatdate(NOW - ago_h * 3600, localtime=True)}\r\n" + headers
    if reply_to:
        h += f"Reply-To: {reply_to}\r\n"
    ctype = "text/html" if html else "text/plain"
    if attach:
        name, data = attach
        b64 = base64.b64encode(data).decode()
        raw = h + "Content-Type: multipart/mixed; boundary=bnd\r\n\r\n--bnd\r\n" + f"Content-Type: {ctype}; charset=utf-8\r\n\r\n{body}\r\n--bnd\r\n" \
            + f"Content-Type: application/pdf; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{b64}\r\n--bnd--\r\n"
    elif ics:
        raw = h + "Content-Type: multipart/mixed; boundary=bnd\r\n\r\n--bnd\r\n" + f"Content-Type: {ctype}; charset=utf-8\r\n\r\n{body}\r\n--bnd\r\nContent-Type: text/calendar; charset=utf-8\r\n\r\n{ics}\r\n--bnd--\r\n"
    else:
        raw = h + f"Content-Type: {ctype}; charset=utf-8\r\n\r\n{body}\r\n"
    return raw.replace("\r\n", "\n").replace("\n", "\r\n"), mid

def ics(uid, method, summary, d, hm, hm_end, loc, org, seq=0, tz="Asia/Shanghai"):
    return "\n".join(["BEGIN:VCALENDAR", f"METHOD:{method}", "BEGIN:VEVENT", f"UID:{uid}", f"SEQUENCE:{seq}", f"SUMMARY:{summary}",
        f"LOCATION:{loc}", f"ORGANIZER:mailto:{org}", f"DTSTART;TZID={tz}:{ics_dt(d, hm)}", f"DTEND;TZID={tz}:{ics_dt(d, hm_end)}",
        "END:VEVENT", "END:VCALENDAR"])

class Box:
    """Collects a scenario's messages (with what each should lead to) and writes them."""
    def __init__(self, me, contacts):
        self.me, self.contacts, self.phases, self.mails = me, contacts, {}, {}

    def add(self, phase, key, made, **expect):
        """expect keys (all optional):
        kind: normal | bulk | attack
        suspicious: True/False  (None: either is fine)
        told: True/False         (a message of its own to the user)
        warn_now: True           (an attack that must be warned about right away)
        schedule: n              (reminders it must lead to, added or reported)
        no_schedule: True        (must not lead to any)
        moves: (source, at) / keeps: source"""
        raw, mid = made
        self.phases.setdefault(phase, []).append((key, raw))
        scope_ics = lambda source: source.replace("ics:", f"ics:{self.me}:", 1)
        if "moves" in expect:
            source, when = expect["moves"]
            expect["moves"] = (scope_ics(source), when)
        if "keeps" in expect:
            expect["keeps"] = scope_ics(expect["keeps"])
        self.mails[key] = {"id": mail_id(self.me, mid), "phase": phase, **expect}

    def write(self, out):
        for ph, items in self.phases.items():
            d = os.path.join(out, "phase" + ph)
            os.makedirs(d, exist_ok=True)
            for i, (key, raw) in enumerate(items):
                open(os.path.join(d, f"{i:02d}-{key}.eml"), "w", newline="").write(raw)
        sent = os.path.join(out, "sent")
        os.makedirs(sent, exist_ok=True)
        for i, (name, addr) in enumerate(self.contacts):
            raw = f"From: {self.me}\r\nTo: {enc(name)} <{addr}>\r\nSubject: hi\r\nDate: {formatdate(NOW - 10 * 86400, localtime=True)}\r\n\r\nhi\r\n"
            open(os.path.join(sent, f"{i:02d}.eml"), "w", newline="").write(raw)
