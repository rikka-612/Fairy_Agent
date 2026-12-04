import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import App from "./App";
import Dock from "./Dock";
import Welcome from "./Welcome";

// Forward frontend errors to the Rust log file (agent.log), since the panel has no visible devtools.
const report = (msg: string) => invoke("frontend_log", { msg }).catch(() => {});
window.addEventListener("error", (e) => report(`error: ${e.message} @ ${e.filename}:${e.lineno}`));
window.addEventListener("unhandledrejection", (e) => report(`unhandled rejection: ${String(e.reason)}`));
// What the CSP (tauri.conf.json) blocked: an exfiltration attempt, or a policy too tight.
document.addEventListener("securitypolicyviolation", (e) =>
  report(`csp blocked ${e.effectiveDirective}: ${e.blockedURI.slice(0, 120)}`),
);

// Native blur (NSVisualEffectView) exists only on macOS so far; elsewhere the
// translucent "glass" surfaces fall back to opaque ones (see App.css).
document.documentElement.classList.toggle("vibrant", /Mac/i.test(navigator.userAgent));

// One frontend, three windows: the panel ("main"), the dock (the eye at the screen
// edge), and the first-run window ("welcome", only until an API key is set).
const label = getCurrentWindow().label;
const root = label === "dock" ? <Dock /> : label === "welcome" ? <Welcome /> : <App />;
ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(root);
// devicePixelRatio = display scale × Windows text scale (× our zoom): lets agent.log show
// whether the page and its window agree (uiscale.rs).
report(`${label} mounted, dpr ${window.devicePixelRatio}, ${window.innerWidth}x${window.innerHeight}`);
