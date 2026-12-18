import unittest,sys,json
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from sparse import minimal,quantities,missing
def calls(name,**a):return [{"name":name,"arguments":json.dumps(a)}]
class Test(unittest.TestCase):
    def test_new_domains(self):
        for t,key in [("控制湿度在 45% 以上","45%"),("速度最大值不得大于 5.75m/s","5.75m"),("at most 80 MB","80MB"),("温度不低于 -3°C","-3°C"),("latency ≤ 23µs","23µs")]:
            self.assertIn(key,quantities(t))
    def test_not_every_number_is_a_boundary(self):
        self.assertEqual(quantities("Track 12. Deliver 9 new samples using 80Gbps equipment."),[])
    def test_advisory_on_changed_values(self):
        req=["1.2kW"]
        for name,data in [("editor_update",dict(files={"power.ts":"const max = '1.3kW'"})),("form_fill",dict(fields={"power":"1.4kW"})),("document_replace",dict(text="功率为 1.5kW"))]:
            self.assertEqual(missing(req,calls(name,**data)),req)
        self.assertEqual(missing(req,calls("document_replace",text="功率为 1.2 kW")),[])
        self.assertEqual(missing(req,calls("observe",app_name="1.4kW")),[])
        self.assertEqual(missing(req,calls("document_replace",text="1200W")),[])
    def test_schemas_deferred_but_no_broadening(self):
        z=[{"function":{"name":n}} for n in ["observe","document_replace","run_steps","browser_click","finish"]]
        self.assertEqual(minimal(z,set()),z)
        self.assertEqual(minimal(z,{"document_replace"}),z[:2]+z[3:])
if __name__=="__main__":unittest.main()
