"""Optional B3 verdict schema. The B2 comparison never loads this adapter."""
from pathlib import Path
import sys
sys.path.insert(0,str(Path(__file__).resolve().parent.parent))
from v2 import observer

finding={"type":"object","additionalProperties":False,"required":["goal","state","row"],
    "properties":{"goal":{"type":"string"},"state":{"type":"string","enum":["confirmed","pending","violated"]},
                  "row":{"type":"integer","minimum":0}}}
observer.SCHEMA["properties"].update(findings={"type":"array","maxItems":6,"items":finding},
                                     undo_row={"type":["integer","null"]})
observer.SCHEMA["required"].extend(["findings","undo_row"])
if __name__=="__main__":observer.main()
