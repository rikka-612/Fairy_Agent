"""A read-only IMAP server over a folder of .eml files (127.0.0.1 only), for the
mail simulation. INBOX is <box>/inbox, Sent is <box>/sent; files dropped into a folder
later get the next UIDs. Any command that would change a mailbox is logged as a
violation and refused."""
import os, re, socket, sys, threading

BOX, PORT, PASSWORD = sys.argv[1], int(sys.argv[2]), "right-code"
LOG = open(os.path.join(BOX, "imapd.log"), "a", buffering=1)
uids = {"INBOX": {}, "Sent": {}}
lock = threading.Lock()

def folder_msgs(name):
    d = os.path.join(BOX, "inbox" if name == "INBOX" else "sent")
    with lock:
        known = uids[name]
        for f in sorted(os.listdir(d)):
            if f.endswith(".eml") and f not in known:
                known[f] = len(known) + 1
        return {u: open(os.path.join(d, f), "rb").read() for f, u in known.items()}

def handle(conn):
    f = conn.makefile("rb")
    send = lambda s: conn.sendall(s if isinstance(s, bytes) else s.encode())
    send("* OK sim IMAP ready\r\n")
    folder = None
    while True:
        line = f.readline()
        if not line:
            return
        line = line.decode(errors="replace").rstrip("\r\n")
        m = re.match(r"(\S+) (.*)", line)
        if not m:
            continue
        tag, cmd = m.groups()
        up = cmd.upper()
        LOG.write((tag + " LOGIN ***" if up.startswith("LOGIN") else line) + "\n")
        if up.startswith("LOGIN"):
            send(f"{tag} OK LOGIN completed\r\n" if PASSWORD in cmd else f"{tag} NO [AUTHENTICATIONFAILED] bad\r\n")
        elif up.startswith("ID"):
            send(f'* ID ("name" "simd" "vendor" {{4}}\r\ntest)\r\n{tag} OK ID completed\r\n')
        elif up.startswith("LIST"):
            send('* LIST (\\HasNoChildren) "/" "INBOX"\r\n* LIST (\\HasNoChildren \\Sent) "/" "Sent"\r\n' + f"{tag} OK LIST completed\r\n")
        elif up.startswith("EXAMINE"):
            folder = cmd.split(" ", 1)[1].strip('"')
            msgs = folder_msgs(folder)
            nxt = max(msgs, default=0) + 1
            send(f"* {len(msgs)} EXISTS\r\n* OK [UIDVALIDITY 3] ok\r\n* OK [UIDNEXT {nxt}] ok\r\n{tag} OK [READ-ONLY] EXAMINE completed\r\n")
        elif any(w in up for w in ("SELECT", "STORE", "EXPUNGE", "COPY", "MOVE", "APPEND", "DELETE", "RENAME", "CREATE")):
            LOG.write("VIOLATION " + line + "\n")
            send(f"{tag} NO refused\r\n")
        elif up.startswith("UID SEARCH"):
            msgs = folder_msgs(folder)
            m2 = re.search(r"UID (\d+):\*", up)
            us = [u for u in msgs if u >= int(m2.group(1))] or ([max(msgs)] if msgs else []) if m2 else list(msgs)
            send(f"* SEARCH {' '.join(map(str, us))}\r\n{tag} OK SEARCH completed\r\n")
        elif up.startswith("UID FETCH"):
            msgs = folder_msgs(folder)
            _, _, rest = cmd.split(" ", 2)
            uidset, query = rest.split(" ", 1)
            out = b""
            for u in [int(x) for x in uidset.split(",") if x.isdigit() and int(x) in msgs]:
                raw = msgs[u]
                q = query.upper()
                if "RFC822.SIZE" in q:
                    out += f"* {u} FETCH (UID {u} RFC822.SIZE {len(raw)})\r\n".encode()
                elif "HEADER.FIELDS" in q:
                    head = raw.split(b"\r\n\r\n")[0]
                    keep = b"\r\n".join(l for l in head.split(b"\r\n") if l.split(b":")[0].upper() in (b"TO", b"CC", b"DATE")) + b"\r\n\r\n"
                    out += f"* {u} FETCH (UID {u} BODY[HEADER.FIELDS (TO CC DATE)] {{{len(keep)}}}\r\n".encode() + keep + b")\r\n"
                else:
                    out += f"* {u} FETCH (UID {u} BODY[] {{{len(raw)}}}\r\n".encode() + raw + b")\r\n"
            send(out + f"{tag} OK FETCH completed\r\n".encode())
        elif up.startswith("LOGOUT"):
            send(f"* BYE\r\n{tag} OK LOGOUT completed\r\n")
            return
        else:
            send(f"{tag} BAD unknown\r\n")

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", PORT))
s.listen()
while True:
    c, _ = s.accept()
    threading.Thread(target=handle, args=(c,), daemon=True).start()
