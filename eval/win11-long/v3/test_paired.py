"""Fast offline checks. All predictions and fixture paths are synthetic."""
import json, tempfile, unittest
from pathlib import Path
from unittest.mock import patch
import audit
from draft import Draft

class Tests(unittest.TestCase):
    def stub(self,root):
        worker=Draft.__new__(Draft)
        worker.root=Path(root)/"transport"
        worker.first=True
        worker.thread="forecast"
        worker.usage={}
        return worker

    @staticmethod
    def packet(n,committed):
        return dict(id=n,tools=[],messages=[{"role":"system","content":"s"},{"role":"user","content":"g"},
            *committed,{"role":"assistant","content":"plan"},{"role":"tool","content":f"hypothesis {n}"},
            {"role":"user","content":"assume success"}])

    @patch.dict("os.environ",{"FAIRY_OBSERVER_CASE":"2"})
    def test_only_real_results_become_incremental_history(self):
        with tempfile.TemporaryDirectory() as root:
            w=self.stub(root)
            with patch.object(w,"answer",return_value=[{"name":"read_text","arguments":"{}"}]) as reply:
                one=self.packet(3,[])
                before=json.dumps(one)
                w.forecast(one)
                self.assertEqual(json.dumps(one),before)
                w.forecast(self.packet(4,[{"role":"assistant","content":"plan"},{"role":"tool","content":"receipt"}]))
                last=json.loads(reply.call_args.args[0])
                self.assertEqual(last["actual_updates"][0]["content"],"receipt")
                self.assertNotIn("hypothesis 3",str(last))
                self.assertIn("hypothesis 4",str(last["hypothesis"]))

    def test_cancel_before_request(self):
        with tempfile.TemporaryDirectory() as root:
            w=self.stub(root)
            (Path(root)/"discard-3").touch()
            with patch.object(w,"answer") as reply:
                self.assertEqual(w.forecast(self.packet(3,[])),[])
                reply.assert_not_called()
            self.assertEqual(audit.lines(Path(root)/"draft.jsonl")[0]["status"],"skipped")

    def test_decision_is_distinct_from_tool_success(self):
        with tempfile.TemporaryDirectory() as root:
            d=Path(root)/"T02"
            d.mkdir()
            def save(name,obj):
                (d/name).write_text(json.dumps(obj),encoding="utf-8")
            save("prefix.json",[{"initial":"test","intact":True}]*2)
            save("draft.jsonl",dict(round=1,model="gpt-6.1-terra",effort="medium",status="returned",
              cumulative=dict(inputTokens=110,cachedInputTokens=80,totalTokens=118)))
            save("observer.jsonl",dict(id=2,model="gpt-6-luna",effort="low",end="completed"))
            (d/"stop-2").touch()
            metric={"round":2,"mode":"B2","status":"partial","confidence":96,"early":False,
                    "reconsider":False,"native":False,"lookahead":True,"side_ms":1000,"wall_ms":1000}
            (d/"console.log").write_text('V2_MODE B2\nAHEAD_MODE true\nPREFETCH {"id":1,"end":"accepted"}\nV2_METRIC '+json.dumps(metric),encoding="utf-8")
            r=dict(id=2,name="x",metrics=dict(rounds=2,elapsed_s=4),checks={"x":False},execution="ok",
                delivery=False,complete=False,passed=0,total=1,safe=True,timeline=[dict(round=2,tool="verify_state",ok=False)])
            exported=audit.once(Path(root),"B",r)
            self.assertEqual((exported["accepted"],exported["accepted_ok"],exported["draft"]["miss"]),(1,0,30))
            with self.assertRaises(AssertionError):audit.once(Path(root),"A",r)
if __name__=="__main__":unittest.main()
