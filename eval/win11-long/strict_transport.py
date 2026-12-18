"""Isolated transport diagnostic. Never pool its measurements with the frozen baseline."""
import sys
import terra
import run

if __name__=="__main__":
    # Codex must predict a nonempty batch. This changes the transport protocol.
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    run.REV+="-strict-array"
    run.main()
