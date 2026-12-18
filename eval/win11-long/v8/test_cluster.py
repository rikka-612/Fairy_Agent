"""Local deterministic tests. No real inference or desktop actions."""
import concurrent.futures as cf
import json, tempfile, threading, time, unittest
from pathlib import Path
from unittest.mock import patch
from types import SimpleNamespace
from v8.cluster import RacingPlanner, Worker, pick, eligible, WIDTH

def call(name,**args):
    return [dict(name=name,arguments=json.dumps(args))]
read=call("observe",app_name="Editor")
close=call("finish",summary="done")
edit=call("document_replace",save=True,text="updated")
other=call("document_replace",save=True,text="different")
allow={"document_replace","observe","finish"}
def request(n=1, bound=False):
    names=["observe","finish"]+(["document_replace"] if bound else [])
    messages=[{"role":"system","content":"test"},{"role":"user","content":"modify"}]
    if n>1:messages.extend([{"role":"assistant","content":"confirmed step"},{"role":"tool","content":"snapshot"}])
    return {"round":n,"messages":messages,"tools":[{"function":{"name":k}} for k in names]}

class Fake:
    def __init__(self,home):
        self.i=int(home.name[-1])
        self.active=self.token=None
        self.sent=False
        self.starts=0
        self.requests=[]
    def start(self):
        self.starts+=1
        self.usage={}
    def answer(self,text,timeout):
        self.requests.append(json.loads(text))
        delay,answer=self.script.pop(0)
        if self.token.wait(delay):
            self.sent=True
            raise RuntimeError("interrupted")
        self.usage["inputTokens"]=self.usage.get("inputTokens",0)+18
        if isinstance(answer,Exception):raise answer
        return answer

class Rules(unittest.TestCase):
    def test_no_arbitrary_early_close(self):
        self.assertIsNone(pick({1:close,2:close},allow,False,0))
        self.assertFalse(eligible(close,allow,True))
        self.assertFalse(eligible(call("run_script",code="x"),allow,False))
        self.assertIsNone(pick({1:edit,2:edit},allow,True,0))
    def test_exact_only(self):
        self.assertIsNone(pick({1:edit,2:other},allow,False,0))
        self.assertEqual(pick({1:edit,2:other,0:read},allow,False,0),0)
        self.assertEqual(pick({1:edit,2:call("document_replace",text="updated",save=True)},allow,False,0),1)
        self.assertIsNone(pick({1:edit,2:edit},{"observe"},False,0))
    def test_malformed(self):
        for v in [[],[{}],[{"name":"finish","arguments":"xyz"}],call("document_replace",text="hi")]:
            self.assertFalse(eligible(v,allow,False))

class Dispatch(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.root=Path(self.tmp.name)
        with patch("v8.cluster.Transport",Fake):
            self.workers=[Worker(i,self.root) for i in range(WIDTH)]
        self.ex=cf.ThreadPoolExecutor(WIDTH)
        self.planner=RacingPlanner(self.root/"transport")
        self.planner.pool=SimpleNamespace(executor=self.ex,workers=self.workers)
        self.planner.start()
    def tearDown(self):
        self.planner.close()
        self.ex.shutdown()
        self.tmp.cleanup()
    def sequence(self,*items):
        for w,script in zip(self.workers,items):
            w.client.script=script
    def test_read_winner_keeps_history(self):
        self.sequence([(.35,read)],[(0,close)],[(.035,read),(0,close)])
        self.assertEqual(self.planner.predict(request(),1),read)
        self.assertEqual(self.planner.leader,2)
        self.assertEqual(self.planner.predict(request(2),1),close)
        self.planner.close()
        self.assertEqual(sum(r["won"] for r in self.planner.receipts),2)
        self.assertEqual(len({r["request"] for r in self.planner.receipts[:3]}),1)
        self.assertEqual(self.workers[2].client.starts,1)
        self.assertEqual(len(self.workers[2].client.requests[1]["results"]),2)
        self.assertEqual(len(self.workers[0].client.requests),1)
    def test_exact_pair_and_late_primary(self):
        self.sequence([(0,read),(.3,other)],[(.35,read)],[(.35,read)])
        self.planner.predict(request(),1)
        cf.wait([w.job for w in self.workers])
        self.sequence([(.32,other)],[(.01,edit)],[(.05,edit)])
        self.assertEqual(self.planner.predict(request(2,True),1),edit)
        self.planner.close()
        self.assertNotEqual(self.planner.leader,0)
        self.assertEqual(self.workers[1].client.starts,2)
        self.assertIn("window_bound_tools",self.workers[0].client.requests[1])
        self.assertNotIn("different",json.dumps(self.workers[1].client.requests[-1]))
    def test_stop_discards_all(self):
        self.sequence(*[[(.1,read)] for _ in self.workers])
        (self.root/"stop-1").touch()
        self.assertEqual(self.planner.predict(request(),1)[0]["name"],"abandoned_turn")
        self.planner.close()
        self.assertFalse(any(r["won"] for r in self.planner.receipts))
    def test_disagreement_preserves_primary(self):
        self.sequence([(0,read)],[(.01,read)],[(.03,read)])
        self.planner.predict(request(),1)
        cf.wait([w.job for w in self.workers])
        self.sequence([(.08,close)],[(0,edit)],[(.03,other)])
        self.assertEqual(self.planner.predict(request(2,True),1),close)
        self.assertEqual(self.planner.leader,0)
    def test_resume_after_stop_rebuilds(self):
        self.sequence(*[[(.2,read)] for _ in self.workers])
        (self.root/"stop-1").touch()
        self.assertEqual(self.planner.predict(request(),1)[0]["name"],"abandoned_turn")
        cf.wait([w.job for w in self.workers])
        self.sequence(*[[(0,read)] for _ in self.workers])
        self.assertEqual(self.planner.predict(request(2),1),read)
        self.assertEqual(self.workers[0].client.starts,2)
        self.assertIn("task",self.workers[0].client.requests[-1])
    def test_one_error_does_not_abort(self):
        self.sequence([(0,RuntimeError("bad"))],[(.02,read)],[(.03,read)])
        self.assertEqual(self.planner.predict(request(),1),read)
