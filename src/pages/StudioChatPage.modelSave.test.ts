import { describe, expect, it, vi } from "vitest";
import { saveConfigWithRetry } from "./StudioChatPage";

describe("saveConfigWithRetry (model switch persistence)", () => {
  it("does not retry a save that already worked", async () => {
    const save = vi.fn().mockResolvedValue(undefined);
    await expect(saveConfigWithRetry(save, 0)).resolves.toBe(true);
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("retries a transient failure once and reports the switch saved", async () => {
    const save = vi
      .fn()
      .mockRejectedValueOnce(new Error("database is locked"))
      .mockResolvedValueOnce(undefined);
    await expect(saveConfigWithRetry(save, 0)).resolves.toBe(true);
    expect(save).toHaveBeenCalledTimes(2);
  });

  it("gives up after one retry, so a failing save cannot loop", async () => {
    const save = vi.fn().mockRejectedValue(new Error("read-only file system"));
    await expect(saveConfigWithRetry(save, 0)).resolves.toBe(false);
    expect(save).toHaveBeenCalledTimes(2);
  });

  it("waits between attempts (a lock may clear) and not before the first", async () => {
    vi.useFakeTimers();
    try {
      const save = vi
        .fn()
        .mockRejectedValueOnce(new Error("database is locked"))
        .mockResolvedValueOnce(undefined);
      const pending = saveConfigWithRetry(save, 400);
      // First attempt runs immediately; the retry waits for the lock window.
      await Promise.resolve();
      expect(save).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(400);
      await expect(pending).resolves.toBe(true);
      expect(save).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });
});
