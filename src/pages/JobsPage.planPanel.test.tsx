import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { JobsPage } from "./JobsPage";

describe("JobsPage execution graph", () => {
  it("mounts the persisted execution plan panel with a truthful loading state", () => {
    const markup = renderToStaticMarkup(<JobsPage />);
    expect(markup).toContain("EXECUTION PLAN");
    expect(markup).toContain("Loading the persisted execution plan");
    expect(markup).toContain("Synchronize");
  });
});
