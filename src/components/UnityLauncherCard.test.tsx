import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import type { UnityOpenReport, UnityVerifyReport } from "../services/codeWorkspace";
import {
  formatCompileVerdict,
  formatLaunchDetail,
  runUnityLaunch,
  UnityLauncherCard,
} from "./UnityLauncherCard";

const cleanVerdict = (): UnityVerifyReport => ({
  source: "compile",
  logPath: "C:/temp/nexora_unity_compile.log",
  editorPath: "C:/Unity/Hub/Editor/2022.3.16f1/Editor/Unity.exe",
  editorVersion: "2022.3.16f1",
  editorRunning: false,
  errors: [],
  output: "",
  detail: "compiled clean with Unity 2022.3.16f1 in 12.3s",
  refreshed: true,
  durationMs: 12300,
});

const redVerdict = (): UnityVerifyReport => ({
  ...cleanVerdict(),
  errors: [
    { message: "error CS1002: ; expected", file: "Assets/Scripts/Nexora/NexoraGame.cs", line: 42 },
    { message: "error CS0103: boom", file: null, line: null },
  ],
  output: "Assets/Scripts/Nexora/NexoraGame.cs(42): error CS1002: ; expected\nerror CS0103: boom",
  detail: "Unity 2022.3.16f1 reports 2 compile error(s) (12.3s)",
});

const launchedReport = (): UnityOpenReport => ({
  outcome: "launched",
  projectRoot: "C:/games/neon-racer",
  editorPath: "C:/Unity/Hub/Editor/2022.3.16f1/Editor/Unity.exe",
  editorVersion: "2022.3.16f1",
  detail: "opening the project in Unity 2022.3.16f1 — it imports and compiles on load",
});

const focusedReport = (): UnityOpenReport => ({
  ...launchedReport(),
  outcome: "focused",
  editorPath: "",
  detail: "the Editor already has the project open — focused the Unity Editor window so its auto-refresh compiles the changes",
});

describe("runUnityLaunch (one click: check first, then open)", () => {
  it("runs the batchmode compile check BEFORE opening the project", async () => {
    const order: string[] = [];
    const result = await runUnityLaunch(
      {
        verify: async () => {
          order.push("verify");
          return cleanVerdict();
        },
        open: async () => {
          order.push("open");
          return launchedReport();
        },
      },
      (phase) => order.push(`progress:${phase}`),
    );
    // The Editor locks the project once open — the fresh compile must run first.
    expect(order).toEqual([
      "progress:checking",
      "verify",
      "progress:opening",
      "open",
      "progress:done",
    ]);
    expect(result.verdict?.detail).toContain("compiled clean");
    expect(result.opened?.outcome).toBe("launched");
    expect(result.checkError).toBeNull();
  });

  it("still opens the project when the compile check itself cannot run", async () => {
    const result = await runUnityLaunch(
      {
        verify: async () => {
          throw new Error("no installed Unity Editor found (Unity Hub installs discovered on disk)");
        },
        open: async () => launchedReport(),
      },
      () => undefined,
    );
    expect(result.verdict).toBeNull();
    expect(result.checkError).toContain("no installed Unity Editor found");
    expect(result.opened?.outcome).toBe("launched");
  });

  it("keeps going when the code has compile errors — Unity is where the user reads them", async () => {
    const opened: string[] = [];
    const result = await runUnityLaunch(
      {
        verify: async () => redVerdict(),
        open: async () => {
          opened.push("open");
          return launchedReport();
        },
      },
      () => undefined,
    );
    expect(opened).toEqual(["open"]);
    expect(result.verdict?.errors).toHaveLength(2);
    expect(result.opened).not.toBeNull();
  });

  it("reports a failed launch as an error instead of pretending", async () => {
    await expect(
      runUnityLaunch(
        {
          verify: async () => cleanVerdict(),
          open: async () => {
            throw new Error("no installed Unity Editor found — install one in Unity Hub");
          },
        },
        () => undefined,
      ),
    ).rejects.toThrow("no installed Unity Editor found");
  });
});

describe("launcher status lines", () => {
  it("summarizes a clean batchmode compile green", () => {
    expect(formatCompileVerdict(cleanVerdict(), null)).toContain("✓ compiled clean with Unity 2022.3.16f1");
  });

  it("summarizes compile errors red", () => {
    const line = formatCompileVerdict(redVerdict(), null);
    expect(line).toContain("⚠ Unity 2022.3.16f1 reports 2 compile error(s)");
    expect(line).not.toContain("✓");
  });

  it("says so when the check could not run at all", () => {
    expect(formatCompileVerdict(null, "the open project is not a Unity project")).toContain(
      "⚠ compile check unavailable — the open project is not a Unity project",
    );
  });

  it("carries the backend's launch wording through", () => {
    expect(formatLaunchDetail(launchedReport())).toContain("opening the project in Unity 2022.3.16f1");
    expect(formatLaunchDetail(focusedReport())).toContain("the Editor already has the project open");
  });
});

describe("UnityLauncherCard (the one-click button in chat)", () => {
  const html = renderToStaticMarkup(<UnityLauncherCard projectRoot="C:/games/neon-racer" />);

  it("renders the one-click launcher with the generated project path", () => {
    expect(html).toContain("Open in Unity");
    expect(html).toContain("C:/games/neon-racer");
    expect(html).toContain("btn--primary");
    expect(html).toContain("unity-launch");
  });
});
