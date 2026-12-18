"""Offline protocol checks. No app launches or Codex API calls."""
import json,tempfile,unittest
from pathlib import Path
from unittest.mock import patch
from analyze import observer,total,usage
from experiment import Planner,terra,MODES
from matrix import order_for

class Tests(unittest.TestCase):
    def test_order(self):
        blocks=[order_for(i) for i in range(4)]
        for b in blocks: self.assertEqual(set(b),set(MODES))
        for p in zip(*blocks):self.assertEqual(set(p),set(MODES))
        self.assertEqual(len({(x,y) for b in blocks for x,y in zip(b,b[1:])}),12)

    def test_accounting(self):
        a=usage({"inputTokens":500,"cachedInputTokens":400})
        b=usage({"inputTokens":100,"cachedInputTokens":20})
        self.assertEqual(total([a,b])["rate"],70)
        with self.assertRaises(ValueError):usage({"inputTokens":100,"cachedInputTokens":101})

    def test_modes_are_isolated(self):
        with tempfile.TemporaryDirectory() as temp:
            folder=Path(temp)
            e=dict(id=2,model="gpt-6-luna",effort="low",cumulative=dict(inputTokens=1000,cachedInputTokens=500,totalTokens=1050),end="completed")
            events=folder/"observer.jsonl"
            events.write_text(json.dumps(e)+"\n"+json.dumps({**e,"id":3,"cancelled":True,"end":"interrupted"}),encoding="utf-8")
            def evaluate(arm,**kw):
                row={"mode":arm,"native":False,"early":False,"reconsider":False,"round":2,"status":"mismatch",**kw}
                rows=[row,{**row,"round":3,"status":"late","early":False,"reconsider":False}]
                (folder/"console.log").write_text(f"V2_MODE {arm}\n"+"".join("V2_METRIC "+json.dumps(x)+"\n" for x in rows),encoding="utf-8")
                return observer(folder,arm,False)
            with self.assertRaises(ValueError):evaluate("A")
            with self.assertRaises(ValueError):evaluate("B0",reconsider=True)
            with self.assertRaises(ValueError):evaluate("B1",early=True,status="complete")
            self.assertEqual(evaluate("B2",reconsider=True)["updates"],1)
            self.assertEqual(evaluate("B1",native=True,early=True,status="complete")["early"],1)

    def test_prompt_no_rewrite(self):
        with tempfile.TemporaryDirectory() as temp:
            hashes=[]
            def check(arm,port):
                dummy=Planner.__new__(Planner)
                dummy.root=Path(temp)/arm/"transport"
                dummy.root.mkdir(parents=True)
                dummy.first=True
                dummy.previous=0
                messages=[dict(role="system",content=f"http://127.0.0.1:{port}/"),dict(role="user",content=str(dummy.root.parent/"T09.pdf"))]
                before=json.loads(json.dumps(messages))
                def ask(n):return dummy.predict(dict(round=n,messages=messages,tools=[]),3)
                with patch.object(Planner,"answer",return_value=[]):
                    ask(1)
                    self.assertEqual(messages,before)
                    hashes.append(dummy.template)
                    messages.append(dict(role="tool",content="fresh"))
                    ask(2)
                    self.assertTrue(dummy.audit[-1]["intact"])
                    messages[-1]["content"]="different"
                    ask(3)
                    self.assertFalse(dummy.audit[-1]["intact"])
            check("arm0",12345);check("arm1",9876)
            self.assertEqual(hashes[0],hashes[1])

    def test_interrupt_only_outstanding_turn(self):
        with tempfile.TemporaryDirectory() as temp:
            model=Planner.__new__(Planner)
            model.root=Path(temp)/"transport"
            model.root.mkdir()
            model.active_id="a"
            model.thread="t"
            model.active_round=2
            with patch.object(Planner,"send") as send,patch.object(terra.Engine,"event",return_value={}):
                (Path(temp)/"stop-1").touch()
                model.event(10);send.assert_not_called()
                (Path(temp)/"stop-2").touch()
                model.event(10);model.event(10)
                send.assert_called_once()
                self.assertEqual(send.call_args.args[0]["params"],dict(threadId="t",turnId="a"))
if __name__=="__main__":unittest.main()
