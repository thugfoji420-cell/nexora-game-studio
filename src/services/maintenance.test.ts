import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  createMaintenanceCheckpoint,
  listMaintenanceCheckpoints,
  recordCodeAgentChecks,
  rollbackToCheckpoint,
  selfFixPending,
} from "./maintenance";

describe("maintenance service", () => {
  beforeEach(() => invoke.mockReset());

  it("uses the exact maintenance command contracts", async () => {
    invoke.mockResolvedValue([]);

    await createMaintenanceCheckpoint("self-fix: Test");
    await listMaintenanceCheckpoints();
    await listMaintenanceCheckpoints(5);
    await rollbackToCheckpoint("abc1234def5678");
    await recordCodeAgentChecks("run-1", [
      { label: "Test", command: "npm test", ok: false, failure: "exit 1" },
    ]);
    await selfFixPending();

    expect(invoke.mock.calls).toEqual([
      ["maintenance_checkpoint", { label: "self-fix: Test" }],
      ["maintenance_list_checkpoints", { limit: 20 }],
      ["maintenance_list_checkpoints", { limit: 5 }],
      ["maintenance_rollback", { sha: "abc1234def5678" }],
      [
        "record_code_agent_checks",
        {
          runId: "run-1",
          checks: [{ label: "Test", command: "npm test", ok: false, failure: "exit 1" }],
        },
      ],
      ["self_fix_pending"],
    ]);
  });

  it("passes checkpoints and rollback results through untouched", async () => {
    const checkpoint = {
      sha: "abc1234def5678abc1234def5678abc1234def5",
      parentSha: null,
      label: "self-fix: Test",
      createdAtMs: 1700000000000,
      root: "C:/projects/demo",
    };
    invoke.mockResolvedValueOnce(checkpoint);
    await expect(createMaintenanceCheckpoint("self-fix: Test")).resolves.toEqual(checkpoint);

    const rollback = {
      sha: checkpoint.sha,
      label: checkpoint.label,
      restored: true,
      detail: "restored checkpoint abc1234",
    };
    invoke.mockResolvedValueOnce(rollback);
    await expect(rollbackToCheckpoint(checkpoint.sha)).resolves.toEqual(rollback);
  });
});
