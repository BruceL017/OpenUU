import AppKit

// Entry point: if launched as a lightweight `--dock-proxy` helper, run pure AppKit Dock icon mode;
// otherwise run the main OpenUU application with deterministic AppKit window & menu-bar lifecycle.
if !DockProxyRunner.runIfRequested() {
    OpenUUApplicationRunner.runMain()
}
