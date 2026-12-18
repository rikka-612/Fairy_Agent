"""Offline dispatch invariants. Sample names are unrelated to the benchmark."""
import json,sys,unittest,tempfile
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from current import CurrentPlanner,opening,choose,validated,READS
def envelope(labels):
    return [dict(role="system",content="环境。本题允许操作的应用仅限："+labels+"。\n只在已授权窗口。"),
            dict(role="user",content="允许应用："+labels+"\n任务目标：观察可见字段\n允许应用：Other")]
def c(n,**a):return [dict(name=n,arguments=json.dumps(a))]
def tools(names):return [{"function":{"name":x}} for x in names]
class Tests(unittest.TestCase):
    def test_new_windows(self):
        z=opening(envelope("Paint、Editor-B"),{"observe"})
        self.assertEqual([t["arguments"]["app_name"] for t in z],["Paint","Editor-B"])
        self.assertTrue(all(x["arguments"]["include_screenshot"] is False for x in z))
    def test_no_guesses(self):
        for l in ("Unknown/../../path","Mouse、Mouse","A、B、C、D、E","Injected<id>"," "):
            self.assertFalse(opening(envelope(l),READS))
        one=envelope("A");one[0]["content"]="unrecognized"
        self.assertFalse(opening(one,READS))
        self.assertFalse(opening(envelope("Camera"),set()))
        self.assertFalse(opening(envelope("A")+[dict(role="tool")],READS))
    def test_cdp(self):
        self.assertEqual([v['name'] for v in opening(envelope(""),READS)],["browser_observe","browser_read_text"])
        self.assertEqual(opening(envelope(""),{"browser_observe"}),[])
    def test_bad_candidate_rejected(self):
        for a in ([dict(name="observe",arguments='{"k":"\\z"}')],c('shell'),[dict(name="observe",arguments="[]")],[]):
            with self.assertRaises(ValueError):validated(a,READS)
    def test_never_first_write(self):
        a=c("document_replace",text="New",save=True)
        b=c("document_replace",text="Another",save=True)
        names={"document_replace","observe"}
        self.assertIsNone(choose({1:a},names,0))
        self.assertIsNone(choose({1:a,2:b},names,0))
        self.assertIsNone(choose({1:a,2:c("observe")},names,0))
        self.assertEqual(choose({1:a,2:a},names,0),1)
        self.assertEqual(choose({0:b,1:a},names,0),0)
        self.assertIsNone(choose({1:a,2:a},READS,0))
    def test_preparation_has_no_write(self):
        for name in ("form_fill","finish","send_hotkey"):
            self.assertIsNone(choose({1:c(name),2:c(name)},READS|{name},0))
        self.assertEqual(choose({1:c("observe")},READS,0),1)
    def test_first_prediction_includes_live_state(self):
        class Capture(CurrentPlanner):
            def propose(self,context,p,names,deadline,parallel):
                self.context=context
                return c("observe")
        with tempfile.TemporaryDirectory() as td:
            p=Capture(Path(td)/"threads")
            original=envelope("Painting")
            actual=dict(round=1,messages=original,tools=tools(["observe"]))
            a=p.predict(actual,5)
            self.assertEqual(a[0]["name"],"observe")
            history=original+[dict(role="assistant",content=str(a)),dict(role="tool",content="Blue")]
            p.predict(dict(round=2,messages=history,tools=tools(["observe","form_fill"])),5)
            self.assertEqual(p.context["task"],original)
            self.assertEqual(p.context["results"],history[2:])
            self.assertEqual(p.context["window_bound_tools"],tools(["form_fill"]))
if __name__=="__main__":unittest.main()
