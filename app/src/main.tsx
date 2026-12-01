import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import App from "./App";

// Forward frontend errors to the Rust log file (agent.log), since the panel has no visible devtools.
const report = (msg: string) => invoke("frontend_log", { msg }).catch(() => {});
window.addEventListener("error", (e) => report(`error: ${e.message} @ ${e.filename}:${e.lineno}`));
window.addEventListener("unhandledrejection", (e) => report(`unhandled rejection: ${String(e.reason)}`));

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(<App />);
report("frontend mounted");
