/**
 * The version control tool window (Log, Console…). Its title names the selected root's
 * system, "Git" or "SVN", under the version control icon. In a project with both, it
 * follows the selected root, as the actions do.
 */
import { lazyComponent } from "@/ui";
import { registerToolWindow } from "@/workbench/contributions";
import { vcsToolWindowIcon, vcsToolWindowTitle } from "./vcsKind";

// One component for every registration: a new title must not remount the window's content.
const component = lazyComponent<{ id: string }>(() => import("./GitLog").then((m) => m.GitToolWindow), {
  prefetch: true,
});
const headerContent = lazyComponent<{ id: string }>(() => import("./GitLog").then((m) => m.GitTabs));

export function registerVcsToolWindow(): () => void {
  return register("git");
}

function register(kind: "git") {
  return registerToolWindow({
    id: "git",
    title: vcsToolWindowTitle(kind),
    icon: vcsToolWindowIcon(kind),
    anchor: "bottom",
    // Last of the bottom group, below Terminal and Problems, as in IDEA's stripe.
    order: 50,
    component,
    headerContent,
  });
}
