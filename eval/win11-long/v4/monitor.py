"""B4 uses B3's read-only, per-task transport with an explicit past-event type."""
from pathlib import Path
import sys
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from v3.supervised import observer, finding
finding["properties"]["state"]["enum"].append("observed")
observer.SCHEMA["properties"]["findings"]["maxItems"]=4
if __name__=="__main__":observer.main()
