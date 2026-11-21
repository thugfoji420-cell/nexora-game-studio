import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("./assets", () => ({ getAssetThumbnail: vi.fn() }));

import { getAssetThumbnail } from "./assets";
import {
  clearAssetThumbnailCache,
  loadAssetThumbnail,
  presentThumbnailError,
} from "./assetThumbnails";

const mockedThumbnail = vi.mocked(getAssetThumbnail);

describe("loadAssetThumbnail", () => {
  beforeEach(() => {
    clearAssetThumbnailCache();
    mockedThumbnail.mockReset();
  });

  it("reuses a cached thumbnail instead of asking twice", async () => {
    mockedThumbnail.mockResolvedValue("data:image/png;base64,AAA");

    const first = await loadAssetThumbnail("asset-1");
    const second = await loadAssetThumbnail("asset-1");

    expect(second).toBe(first);
    expect(mockedThumbnail).toHaveBeenCalledTimes(1);
  });

  it("keeps separate assets independent", async () => {
    mockedThumbnail.mockResolvedValueOnce("data:image/png;base64,AAA");
    mockedThumbnail.mockResolvedValueOnce("data:image/png;base64,BBB");

    await expect(loadAssetThumbnail("asset-1")).resolves.toContain("AAA");
    await expect(loadAssetThumbnail("asset-2")).resolves.toContain("BBB");
    expect(mockedThumbnail).toHaveBeenCalledTimes(2);
  });

  it("does not cache a failure, so a restored file recovers", async () => {
    mockedThumbnail
      .mockRejectedValueOnce(new Error("master file is missing"))
      .mockResolvedValueOnce("data:image/png;base64,BBB");

    await expect(loadAssetThumbnail("asset-3")).rejects.toThrow("master file is missing");
    await expect(loadAssetThumbnail("asset-3")).resolves.toContain("BBB");
    expect(mockedThumbnail).toHaveBeenCalledTimes(2);
  });
});

describe("presentThumbnailError", () => {
  it("names the real reason a row has no picture", () => {
    expect(presentThumbnailError("master file is missing")).toBe("File missing");
    expect(presentThumbnailError("this image cannot be decoded")).toBe("Cannot be decoded");
    expect(presentThumbnailError("this image is too large to thumbnail")).toBe(
      "Too large to preview",
    );
    expect(presentThumbnailError(new Error("something unexpected"))).toBe("Preview unavailable");
  });
});
