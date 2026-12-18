"""Codex transport for the Live executor. Each execution has fresh authority."""
from suite import DeltaPlanner as BasePlanner, NATIVE, terra


class LivePlanner(BasePlanner):
    def __init__(self, root):
        super().__init__(root)
        self.catalog = {}

    def propose(self, context, p, names, deadline, parallel):
        # The automatic observation is local. Only the resulting active
        # catalog is relevant on the *first* network turn. Keep stable fields
        # first and don't retain a permission merely because a schema is cached.
        schemas = {f["function"]["name"]: f for f in p["tools"]}
        if "task" in context:
            context["tools"] = p["tools"]
            fixed = ("instructions", "tools", "execution_policy", "planning_notes")
            context = {**{k: context[k] for k in fixed if k in context},
                       **{k: v for k, v in context.items() if k not in fixed}}
            self.catalog = {}
        elif "allowed_tools" in context and not self.deferred:
            # Rust can restore the driver list after a compact first turn.
            # DeltaPlanner already covers newly available native adapters.
            extra = [v for k,v in schemas.items()
                     if k not in NATIVE and self.catalog.get(k) != terra.concise(v)]
            if extra:
                context["driver_tools"] = extra
        if "task" in context or "allowed_tools" in context:
            self.catalog = {k: terra.concise(v) for k,v in schemas.items()}
        return super().propose(context, p, names, deadline, parallel)
