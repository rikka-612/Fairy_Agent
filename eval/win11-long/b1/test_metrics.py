"""Offline checks for the post-run B1 reports."""
import unittest
from compare_b1 import aggregate,observer_record,usage_summary
from numeric_review import normalized

def timing(round,status):
    return dict(round=round,status=status,reconsider=False,extra_ms=1,overlap_ms=2,saved_bytes=0)

def event(round,end="completed",cancelled=False,cumulative=None):
    return {"id":round,"end":end,"model":"gpt-6-luna","effort":"low","cancelled":cancelled,
            "cumulative":cumulative or {}}

class ObserverAccounting(unittest.TestCase):
    def test_interruptions_do_not_duplicate_usage(self):
        u={"inputTokens":120,"totalTokens":123,"outputTokens":3,"cachedInputTokens":100}
        r=observer_record([timing(2,"clear"),timing(3,"timeout"),timing(4,"timeout")],
                          [event(2,cumulative=u),event(3,"interrupted",True,u),event(4,"skipped",True)])
        self.assertEqual(r["usageUpdates"],1)
        self.assertEqual(r["usage"]["totalTokens"],123)
        self.assertEqual(r["usage"]["uncached"],20)
        self.assertEqual(r["returned"],1)

    def test_late_usage_does_not_count_as_in_time(self):
        u={"inputTokens":125,"totalTokens":130,"outputTokens":5,"cachedInputTokens":0}
        r=observer_record([timing(1,"timeout")],[event(1,"completed",True,u)])
        self.assertEqual(r["usage"]["uncached"],125)
        self.assertEqual(r["returned"],0)
        with self.assertRaises(ValueError):
            observer_record([timing(1,"clear")],[event(1,"completed",True,u)])

    def test_weighted_cache_rate(self):
        r=usage_summary([{"inputTokens":1000,"cachedInputTokens":900},{"inputTokens":200,"cachedInputTokens":60}])
        self.assertEqual(r["cachePct"],80)
        self.assertEqual(r["uncached"],240)
        self.assertIsNone(usage_summary([])["cachePct"])

    def test_first_request_is_per_task_not_per_suite(self):
        one=observer_record([timing(2,"timeout"),timing(3,"clear")],
                            [event(2,"interrupted",True),event(3)])
        two=observer_record([timing(1,"limited")],[event(1)])
        r=aggregate([{"observer":x} for x in (one,two,observer_record([],[]))])
        self.assertEqual(r["first"],{"parallel":2,"returned":1})
        self.assertEqual(r["later"],{"parallel":1,"returned":1})

    def test_money_review_only_changes_grouped_currency(self):
        self.assertEqual(normalized("报价 20,160元，税 1，000，000 元"),"报价 20160元，税 1000000 元")
        for s in ("20,16元","100,00,000 元","编号 23,123","1,234,56元","1,234.50元","23,000项"):
            self.assertEqual(normalized(s),s)

if __name__=="__main__":unittest.main()
