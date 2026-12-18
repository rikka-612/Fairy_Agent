import concurrent.futures as cf
import tempfile, unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
from v9.run_b9 import OpeningPlanner
from v8.cluster import Worker, WIDTH
from v8.test_cluster import Fake, request, read, edit

class Opening(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.root=Path(self.tmp.name)
        with patch("v8.cluster.Transport",Fake):
            self.workers=[Worker(i,self.root) for i in range(WIDTH)]
        self.pool=cf.ThreadPoolExecutor(WIDTH)
        self.p=OpeningPlanner(self.root/"transport")
        self.p.pool=SimpleNamespace(executor=self.pool,workers=self.workers)
        self.p.start()
    def tearDown(self):
        self.p.close()
        self.pool.shutdown()
        self.tmp.cleanup()
    def test_no_competing_writes(self):
        for w in self.workers:w.client.script=[(.02 if w.i==1 else .25,read),(0,edit)]
        self.assertEqual(self.p.predict(request(),2),read)
        cf.wait([w.job for w in self.workers])
        self.assertEqual(self.p.predict(request(2,True),2),edit)
        self.assertEqual(len(self.p.receipts),4)
        self.assertEqual(self.p.receipts[-1]["lane"],1)
        self.assertIn("window_bound_tools",self.workers[1].client.requests[-1])
    def test_rebuild_after_real_interrupt(self):
        for w in self.workers:w.client.script=[(.4,read)]
        (self.root/"stop-1").touch()
        self.assertEqual(self.p.predict(request(),2)[0]["name"],"abandoned_turn")
        cf.wait([w.job for w in self.workers])
        for w in self.workers:w.client.script=[(0,read)]
        self.assertEqual(self.p.predict(request(2),2),read)
        self.assertEqual(self.workers[0].client.starts,2)
        self.assertIn("task",self.workers[0].client.requests[-1])
        self.assertEqual(len(self.p.receipts),4)
