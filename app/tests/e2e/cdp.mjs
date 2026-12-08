// End-to-end tests for the CDP background browser (computer/cdp.rs). Serves the
// fixture sites and runs the Rust test that drives a real headless Chrome through
// the same calls the agent's tools make.
//
//   cd app/src-tauri && cargo test --lib --no-run
//   FAIRY_TEST_BINARY=<path to the app_lib test binary> node tests/e2e/cdp.mjs [long]
import { spawn } from "node:child_process";
import { startSites } from "./sites.mjs";

const binary = process.env.FAIRY_TEST_BINARY;
if (!binary) throw new Error("set FAIRY_TEST_BINARY to the app_lib test binary");
const site = await startSites();
const test = process.argv[2] === "long" ? "computer::cdp::tests::e2e_cdp_long_flows" : "computer::cdp::tests::e2e_cdp_session";
const child = spawn(binary, [test, "--ignored", "--exact", "--nocapture", "--test-threads=1"], {
  env: { ...process.env, FAIRY_E2E_SITE: site.url("") },
  stdio: "inherit",
});
const code = await new Promise(resolve => child.on("exit", resolve));
site.close();
process.exitCode = code;
