from pathlib import Path
import sys,unittest
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from semantic import conflicts,limits
class Comparisons(unittest.TestCase):
    def test_boundaries(self):
        for goal,key in [("低于 24°C",("24°C","<")),("至少 1.8 m",("1.8m",">=")),("不超过 40%",("40%","<=")),("12V以上",("12V",">=")),("0.5kg以下",("0.5kg","<=")),("at most 95ms",("95ms","<=")),("20kW or more",("20kW",">=")),("42dB 以下不含本数",("42dB","<"))]:
            self.assertEqual(list(limits(goal)),[key],goal)
    def test_reversed_and_unrelated(self):
        for goal,out,wanted in [("2s以内","timeout < 2s",True),("2s以内","2s >= timeout",False),("15% 以上","15% < ratio",True),("最大容量 25L","volume < 5L",False),("缓冲区不得超过 2GB","size<=2GB",False),("至少 20kg","weight > 20kg",True)]:
            entry={"name":"document_replace","arguments":{"text":out}}
            self.assertEqual(bool(conflicts(goal,[entry])),wanted,out)
    def test_never_rewrites(self):
        goal="延迟至少 5ms"
        a=[{"name":"editor_update","arguments":{"files":{"timer.ts":"delay > 5ms"}}}]
        self.assertEqual(conflicts(goal,a),["5ms"])
        self.assertEqual(a[0]["arguments"]["files"]["timer.ts"],"delay > 5ms")
if __name__=="__main__":unittest.main()
