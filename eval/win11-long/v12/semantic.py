"""Check explicit range endpoints, retain authorization, cache the stable prefix."""
import re,time
from v11.sparse import SparsePlanner, NATIVE, QUANTITY
from v2.experiment import run

# Inequality words are scoped to the adjacent quantity. A hint never edits
# a request or machine-generates content. Only the planner can resolve it.
LEFT=[
    ("<=",r"(?:at most|no more than|not more than|至多|不超过|不得超过|最多|小于等于|不大于|≤|<=)"),
    (">=",r"(?:at least|no less than|not less than|至少|不低于|不少于|最少|大于等于|不小于|≥|>=)"),
    ("<",r"(?:less than|strictly below|小于|低于|少于|<)"),
    (">",r"(?:greater than|more than|strictly above|大于|高于|超过|>)"),
]
RIGHT=[("<",r"(?:以下|以内)[,，、 ]*不含"),(">",r"以上[,，、 ]*不含"),
       ("<=",r"(?:及以下|以下|以内|or less\b|or lower\b)"),(">=",r"(?:及以上|以上|起步|或更高|or more\b|or higher\b)")]
REVERSE={"<":">",">":"<","<=":">=",">=":"<="}
def limits(text):
    for m in QUANTITY.finditer(text):
        before=text[max(0,m.start()-30):m.start()].rstrip()
        after=text[m.end():m.end()+30].lstrip()
        left=next((op for op,pat in LEFT if re.search(pat+r"$",before,re.I)),None)
        right=next((op for op,pat in RIGHT if re.match(pat,after,re.I)),None)
        if not left and not right:
            comp=re.match(r"^(<=|>=|<|>)",after)
            if comp:right=REVERSE[comp[1]]
        if left and right and left!=right:continue
        if left or right:yield m.group(1)+m.group(2),left or right
def conflicts(goal,answer):
    allowed=set(limits(goal))
    body=[]
    for c in run.unpack(answer):
        a=c["arguments"]
        if c["name"]=="document_replace":body.append(a.get("text"))
        if c["name"] in {"editor_update","form_fill"}:
            for k in ("files","fields"):
                if isinstance(a.get(k),dict):body.extend(a[k].values())
    changed={pair for s in body if isinstance(s,str) for pair in limits(s) if pair not in allowed}
    return sorted({n for n,_ in changed if any(n==k for k,_ in allowed)})
HINT="""Preserve conventional syntax and compatibility with the existing application. Prefer established portable constructs unless a modern feature is explicitly requested. Never reinterpret a limit as strict when it includes the endpoint.
When the current goal allows it, read multiple known links together. Never infer a URL or act on an unseen control. For a same-page operation group independent field edits in one turn; any authorized action that depends on their success waits for readback. Only describe what was verified. Do not repeat the same supporting data in the final summary."""
class VerifiedPlanner(SparsePlanner):
    goal=""
    def propose(self,context,p,names,deadline,parallel):
        if "task" in context:
            self.goal=context["task"][1]["content"]
            rules=sorted(set(limits(self.goal)))[:16]
            context["check_limits"]=[op+" "+n for n,op in rules]
            context["planning_notes"]=HINT
        # Independent read-only workers cannot win an already bound mutation.
        # Keep the full capability set available for later UI fallback.
        answer=super().propose(context,p,names,deadline,parallel)
        if self.reviewed or self.rebuild:return answer
        differences=conflicts(self.goal,answer)
        if not differences:return answer
        self.reviewed=True
        winner=next(r for r in reversed(self.receipts) if r["won"])
        winner.update(won=False,held_for_review=True)
        return super().propose(dict(allowed_tools=sorted(names),
            review="The proposal has not been executed. Its comparison operators disagree with the requested inclusive or exclusive bounds. Check the units and endpoints and return the complete corrected action. If the conversion was essential, keep it.",
            flagged=differences),p,names,deadline,False)
