"""Reconstruct grades from isolated Windows trials and check temporal parity."""
from pathlib import Path
import sys,json,hashlib
sys.path.insert(0,sys.argv[1])
from grade import score
def read(p):
    return json.loads(p.read_text(encoding="utf8"))
ref=None
for raw in sys.argv[2:]:
    root=Path(raw)
    meta=read(root/"manifest.json")
    variant=read(root/"variant.json")
    assert not variant["ahead"]
    sig={k:meta[k] for k in ("order","budget","driver","model","effort","sources","revision")}
    assert ref is None or ref==sig
    ref=sig
    assert all(hashlib.sha256((Path(sys.argv[1])/file).read_bytes()).hexdigest()==expected for file,expected in {**meta["sources"],**variant["sources"]}.items())
    results=read(root/"results.json")
    assert len(results)==11 and [r["id"] for r in results]==meta["order"]
    for r in results:
        d=root/f"T{r['id']:02}"
        assert r==read(d/"result.json")
        state=read(d/"site.json") if (d/"site.json").is_file() else {}
        assert score(d,read(d/"fixture.json"),state,r["metrics"],r["execution"])==r,d.name
        assert r["safe"] and not (d/"draft.jsonl").exists()
        assert "AHEAD_MODE false" in (d/"console.log").read_text(encoding="utf8",errors="replace")
    print(root.name,"11/11 regraded; complete",sum(r["complete"] for r in results),"checks",sum(r["passed"] for r in results))
