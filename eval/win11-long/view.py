"""Render a self-contained, read-only Windows benchmark report with optional paired results."""
import argparse,json
from pathlib import Path
from report import load_trial, validate, totals

def build(source,dest):
    trial=load_trial(source)
    validate(trial)
    if trial["manifest"]["arm"]!="A": raise ValueError("expected baseline")
    text=Path(__file__).with_name("view.html").read_text(encoding="utf-8")
    data=json.dumps(dict(trial,totals=totals(trial)),ensure_ascii=False,separators=(",",":")).replace("<","\\u003c")
    dest.write_text(text.replace("__BASELINE_JSON__",data),encoding="utf-8")
if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("source",type=Path)
    p.add_argument("dest",type=Path)
    a=p.parse_args()
    build(a.source,a.dest)
