import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import App from "./App";
import Dock from "./Dock";
import Welcome from "./Welcome";
import CuOverlay from "./CuOverlay";
import LiveWindow from "./live/Native";
import CdpBrowser from "./CdpBrowser";
import "./theme-zzz.css";

// Forward frontend errors to the Rust log file (agent.log), since the panel has no visible devtools.
const report = (msg: string) => invoke("frontend_log", { msg }).catch(() => {});
window.addEventListener("error", (e) => report(`error: ${e.message} @ ${e.filename}:${e.lineno}`));
window.addEventListener("unhandledrejection", (e) => report(`unhandled rejection: ${String(e.reason)}`));
// What the CSP (tauri.conf.json) blocked: an exfiltration attempt, or a policy too tight.
document.addEventListener("securitypolicyviolation", (e) =>
  report(`csp blocked ${e.effectiveDirective}: ${e.blockedURI.slice(0, 120)}`),
);

// No frosted glass anywhere: every surface is opaque (theme-zzz.css), so the native
// blur (NSVisualEffectView, macOS) stays off and the "vibrant" class is never set.

// One frontend, including the two dedicated Live windows, plus the panel ("main"), the dock (the eye at the screen
// edge), the first-run window ("welcome", only until an API key is set), and the
// Computer Use overlay ("cuoverlay", only while a task drives the screen).
const label = getCurrentWindow().label;
const root =
  label === "live-bar" || label === "live-ink"
    ? <LiveWindow ink={label==="live-ink"} />
    : label === "dock"
    ? <Dock />
    : label === "welcome"
      ? <Welcome />
      : label === "cuoverlay"
        ? <CuOverlay />
        : label === "cdpbrowser"
          ? <CdpBrowser />
          : <App />;
ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(root);
// devicePixelRatio = display scale × Windows text scale (× our zoom): lets agent.log show
// whether the page and its window agree (uiscale.rs).
report(`${label} mounted, dpr ${window.devicePixelRatio}, ${window.innerWidth}x${window.innerHeight}`);
