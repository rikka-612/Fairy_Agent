"""Sparse branching for the current state. One authorized action channel."""
import re
from v10.current import CurrentPlanner,NATIVE,POLICY
from v2.experiment import run

# Parse quantities conservatively. This is a planning hint, not a validator
# of prose. Conversions and derived arithmetic remain the planner's job.
QUANTITY=re.compile(r'(?<![A-Za-z0-9_.])([+-]?(?:\d*\.\d+|\d+))\s*([a-zA-Zµμ°%‰]{1,12})(?![a-zA-Zµμ])')
BOUNDS=re.compile(r'以下|以上|以内|及以下|及以上|含本数|不超过|不低于|至少|至多|小于|大于|严格|[<>=≤≥]|at (?:most|least)|no (?:more|less) than|under\b|over\b|maximum|minimum|inclusive|exclusive',re.I)
def quantities(text):
    found=[]
    for m in QUANTITY.finditer(text):
        start=max(0,m.start()-14)
        end=min(len(text),m.end()+14)
        quantity=m.group(1)+m.group(2)
        if BOUNDS.search(text[start:end]) and quantity not in found:found.append(quantity)
    return found[:16]
def missing(required,answer):
    # Advisory only. Flag different limits for the same unit in a proposed
    # self-contained edit. Never "fix" code by string substitution.
    bodies=[]
    for c in run.unpack(answer):
        a=c["arguments"]
        if c["name"]=="editor_update" and isinstance(a.get("files"),dict):
            bodies.extend(x for x in a["files"].values() if isinstance(x,str))
        if c["name"]=="document_replace" and isinstance(a.get("text"),str):
            bodies.append(a["text"])
        if c["name"]=="form_fill" and isinstance(a.get("fields"),dict):
            bodies.extend(x for x in a["fields"].values() if isinstance(x,str))
    actual={m.group(1)+m.group(2) for s in bodies for m in QUANTITY.finditer(s)}
    units={m.group(2) for s in bodies for m in QUANTITY.finditer(s)}
    return [x for x in required if x not in actual and QUANTITY.fullmatch(x).group(2) in units]

CONSTRAINTS="""Keep identifiers, literal values, precision, units and endpoints specified in the original request. Check boundary cases before an edit. Unless the user specifies strict inequality, Chinese 以上、以下、以内 include the boundary. Do not shift a stated limit. For calculations retain source units and check totals. Prefer the smallest change compatible with the goal. Keep final summary concise. Include all independent, already authorized reads in one response. After an explicit successful readback avoid redundant verification of the same property."""
def minimal(tools,capabilities):
    if not capabilities:return tools
    # Defer bulky driver schemas when the window already exposes a precise
    # operation. If a fallback becomes necessary, supply the complete schema.
    return [v for v in tools if v["function"]["name"] in {"observe","finish","list_windows","note","ask_user"} or
            v["function"]["name"].startswith("browser_") or v["function"]["name"] in capabilities]
class SparsePlanner(CurrentPlanner):
    deferred=None
    constraints=None
    reviewed=False
    def propose(self,context,p,names,deadline,parallel):
        caps=names&NATIVE
        if "task" in context:
            goal=context["task"][1]["content"]
            self.constraints=quantities(goal)
            context["execution_policy"]=POLICY+"\n"+CONSTRAINTS
            original=context["tools"]
            short=minimal(original,caps)
            context["tools"]=short
            self.deferred=[v for v in original if v not in short]
        elif self.deferred and not (caps-{"form_fill"}):
            # No loss of capability for a subsequent decision on a new page.
            context["driver_tools"]=[t for t in self.deferred if t["function"]["name"] in names]
            self.deferred=None
        if self.constraints:
            context["check_requested_endpoints"]=self.constraints
        return super().propose(context,p,names,deadline,parallel and not caps)

    def answer(self,text,timeout):
        import time
        t=time.monotonic()
        result=super().answer(text,timeout)
        if not self.constraints or self.reviewed or self.rebuild:return result
        gap=missing(self.constraints,result)
        if not gap:return result
        # One model-side review, still on the current immutable state. The
        # unverified plan has never entered the native dispatch loop.
        self.reviewed=True
        winner=next(r for r in reversed(self.receipts) if r["won"])
        winner.update(won=False,held_for_review=True)
        p=self.snapshot
        names={v["function"]["name"] for v in p["tools"]}
        return self.propose(dict(check=gap,allowed_tools=sorted(names),
              review="The last proposal was not executed. The proposed values include the same units but different endpoints from the request. Check intent, conversions, and inclusivity. Return a complete corrected proposal, or retain it only when the differences are required."),
              p,names,t+timeout,False)
