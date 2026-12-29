import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "@fontsource-variable/inter";
import IslandView from "./island/IslandView";
import { api, isTauriRuntime } from "./bridge/api";
import "./styles/base.css";
import "./styles/shell.css";

export type ViewKind = "launcher" | "main" | "island";

const view: ViewKind = "island";
window.addEventListener("keydown", (e) => {
  if (e.ctrlKey && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "q") {
    e.preventDefault();
    void api.quitApp();
  } else if (e.key === "F5") {
    e.preventDefault();
    void api.indexCommand("refresh");
  }
},true);
// This is an app, not a browser: no WebView context menu (Save image, Inspect...) and no
// browser shortcuts (reload, print, find, view source). Text fields keep Cut/Copy/Paste.
window.addEventListener("contextmenu", (event) => {
  const target = event.target as HTMLElement | null;
  if (!target?.closest("input, textarea, [contenteditable='true']")) event.preventDefault();
});
window.addEventListener("keydown", (event) => {
  const key = event.key.toLowerCase();
  const ctrl = event.ctrlKey || event.metaKey;
  if (key === "f5" || key === "f3" || key === "f7" || (ctrl && ["r", "p", "f", "g", "u", "s", "j", "h", "o"].includes(key)) || (ctrl && event.shiftKey && ["i", "j", "c"].includes(key))) {
    event.preventDefault();
  }
});

// Opt-in performance instrumentation (PROTONSEARCH_PERF_HOOKS=1 in the shell):
// mark first-paint after a launcher/island summon and after keyboard selection
// paints, so the benchmark harness can split Win32-visible vs first-pixel time.
if (isTauriRuntime()) {
  void import("@tauri-apps/api/event")
    .then(({ listen }) =>
      listen<{ mode: string }>("perf:show", () => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            const label = view === "island" ? "island-first-paint" : "launcher-first-paint";
            void api.perfMark(label, Date.now()).catch(() => undefined);
          });
        });
      }),
    )
    .catch(() => undefined);
}
document.documentElement.dataset.window = view;
document.documentElement.dataset.theme = window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
document.documentElement.dataset.density = "comfortable";
document.documentElement.dataset.motion = "full";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <IslandView />
  </StrictMode>,
);