import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import App from "./App";

// Forward frontend errors to the Rust log file (agent.log), since the panel has no visible devtools.
const report = (msg: string) => invoke("frontend_log", { msg }).catch(() => {});
window.addEventListener("error", (e) => report(`error: ${e.message} @ ${e.filename}:${e.lineno}`));
window.addEventListener("unhandledrejection", (e) => report(`unhandled rejection: ${String(e.reason)}`));

// Native blur (NSVisualEffectView) exists only on macOS so far; elsewhere the
// translucent "glass" surfaces fall back to opaque ones (see App.css).
document.documentElement.classList.toggle("vibrant", /Mac/i.test(navigator.userAgent));

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(<App />);
report("frontend mounted");
