import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { FbxTwinNote } from "./FbxTwinNote";
import { presentUnityFbxTwin } from "../services/engineDelivery";

const markup = (deployment: Parameters<typeof presentUnityFbxTwin>[0]) =>
  renderToStaticMarkup(<FbxTwinNote note={presentUnityFbxTwin(deployment)} />);

describe("FbxTwinNote", () => {
  it("renders nothing when the deployment carried no contract information", () => {
    expect(markup({})).toBe("");
    expect(markup(null)).toBe("");
    expect(renderToStaticMarkup(<FbxTwinNote note={undefined} />)).toBe("");
  });

  it("states a finalised publication without a warning", () => {
    const html = markup({ fbxPublication: "finalised" });
    expect(html).toContain("FBX twin published");
    expect(html).toContain("publication journal was finalised");
    expect(html).not.toContain("⚠");
    expect(html).not.toContain('role="status"');
  });

  it("warns that an unconfirmed twin is published but not finalised", () => {
    const html = markup({ fbxPublication: "unconfirmed" });
    expect(html).toContain('role="status"');
    expect(html).toContain("journal not finalised");
    expect(html).toContain("kept and will not be rolled back");
    expect(html).not.toContain("refused");
    expect(html).not.toContain("not published");
  });

  it("shows a refusal code as a warning inside a successful deployment", () => {
    const html = markup({ fbxNotPublished: "converter_failed" });
    expect(html).toContain('role="status"');
    expect(html).toContain("FBX twin not published");
    expect(html).toContain("converter_failed");
    expect(html).toContain("not a deployment failure");
    expect(html).toContain("written and retained");
    expect(html).not.toContain("journal");
  });

  it("never presents a deployment without contract information as finalised", () => {
    expect(markup({})).not.toContain("finalised");
    expect(markup({ fbxNotPublished: null })).not.toContain("finalised");
  });
});
