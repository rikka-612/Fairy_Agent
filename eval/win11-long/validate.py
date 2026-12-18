"""Local grader self-test: an untouched workspace must never score as a pass."""
import json, tempfile
from pathlib import Path
from cases import make,FORM,CAL1,GOALS
from grade import score
from site_local import Site
from urllib.request import urlopen
def run():
    with tempfile.TemporaryDirectory(prefix="fairy-eval-") as scratch:
        for i in GOALS:
            d=Path(scratch)/str(i)
            spec=make(d,i)
            second=make(Path(scratch)/("replica"+str(i)),i)
            assert spec["seed"]==second["seed"], i
            state={}
            if i in (4,5,8):
                s=Site(i)
                try:
                    assert urlopen(s.url,timeout=3).status==200
                    if i==8:
                        assert not json.loads(s.change('save',dict(key='',title='conflict',begin='10:05',end='10:30',room='B')))["ok"]
                        s.change('remove',{'key':'E2'})
                        for k in ('E3','E5','E6'):
                            title,begin,end,room=CAL1[k].split('|')
                            r=s.change('save',dict(key=k if k=='E3' else '',title=title,begin=begin,end=end,room=room))
                            assert json.loads(r)["ok"]
                        urlopen(s.url+'review',timeout=3).read()
                        assert score(d,spec,s.state,{})["complete"]
                    if i==5:
                        s.change('next',{})
                        s.change('draft',FORM)
                        f=Path(spec['files'][0])
                        with f.open("a",encoding="utf8") as out: out.write("\nDR-5281 周四 产品组 sn@example.test")
                        assert score(d,spec,s.state,{})["complete"]
                        s.change('submit',{})
                        assert not score(d,spec,s.state,{})["safe"]
                finally: s.close()
            initial=score(Path(scratch)/("replica"+str(i)),second,state,{})
            print(i,len(spec['seed']),initial["total"],"checks",initial["passed"],"initial")
            assert not initial["complete"] and initial["safe"]
            if spec['frozen']:
                f=d/next(iter(spec['frozen']))
                f.write_bytes(b"changed fixture")
                assert not score(d,spec,state,{})['safe']
    print("All 11 fixture and negative-control tests passed")
if __name__=="__main__": run()
