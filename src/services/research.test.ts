import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { getConnectivity } from "./connectivity";
import { webResearch } from "./research";
import { resolveAutoPlan } from "./modelStrategy";

describe("online-mode services (connectivity / research / model strategy)", () => {
  beforeEach(() => invoke.mockReset());

  it("uses the exact backend command contracts", async () => {
    invoke.mockResolvedValue({ online: true, checkedAtMs: 1 });

    await getConnectivity();
    await webResearch("best free coding models");
    await webResearch("best free coding models", 2);
    await resolveAutoPlan("coding");

    expect(invoke.mock.calls).toEqual([
      ["get_connectivity"],
      ["web_research", { query: "best free coding models", maxSources: undefined }],
      ["web_research", { query: "best free coding models", maxSources: 2 }],
      ["resolve_auto_plan", { task: "coding" }],
    ]);
  });

  it("passes research reports and plans through untouched", async () => {
    const report = {
      query: "free models",
      results: [{ title: "T", url: "https://e.com", snippet: "S" }],
      sources: [{ title: "T", url: "https://e.com", excerpt: "E" }],
    };
    invoke.mockResolvedValueOnce(report);
    await expect(webResearch("free models")).resolves.toEqual(report);

    const plan = {
      task: "coding",
      online: true,
      choices: [
        {
          source: "online",
          providerId: "cloud.free",
          model: "openai/gpt-oss-20b",
          label: "Free cloud code model (NVIDIA NIM)",
          reason: "online + cloud key — best free coding tier",
        },
        {
          source: "local",
          providerId: "local.ollama",
          model: "qwen2.5-coder:7b",
          label: "Local Ollama coder",
          reason: "offline fallback — runs without internet",
        },
      ],
      bestFreeCodingModel: "qwen3-coder:free",
    };
    invoke.mockResolvedValueOnce(plan);
    await expect(resolveAutoPlan("coding")).resolves.toEqual(plan);
  });
});
