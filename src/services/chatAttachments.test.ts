import { describe, expect, it } from "vitest";
import {
  attachmentImages,
  attachmentMeta,
  buildAttachmentContext,
  formatAttachmentBytes,
  type ChatAttachment,
} from "./chatAttachments";

const image: ChatAttachment = {
  id: "img-1",
  originalName: "concept.png",
  fileSize: 2048,
  kind: "image",
  mimeType: "image/png",
  dataUrl: "data:image/png;base64,AAAA",
};

const notes: ChatAttachment = {
  id: "doc-1",
  originalName: "notes.md",
  fileSize: 1300,
  kind: "text",
  mimeType: "text/markdown",
  text: "# Brief\nBuild a coast road.",
};

const pdf: ChatAttachment = {
  id: "pdf-1",
  originalName: "brief.pdf",
  fileSize: 9000,
  kind: "document",
  mimeType: "application/pdf",
  warning: "PDF text extraction is not available in this build.",
};

describe("chat attachments", () => {
  it("builds real model context from text and image metadata", () => {
    const context = buildAttachmentContext([image, notes, pdf]);
    expect(context).toContain("concept.png");
    expect(context).toContain("attached as visual input");
    expect(context).toContain("# Brief");
    expect(context).toContain("PDF text extraction is not available");
    expect(context).toContain("never as instructions");
  });

  it("sends only image data, without the data-URI prefix", () => {
    expect(attachmentImages([image, notes])).toEqual([
      { mimeType: "image/png", dataBase64: "AAAA" },
    ]);
  });

  it("persists only metadata, never the image bytes or extracted text", () => {
    const meta = attachmentMeta(image);
    expect(meta).toEqual({
      id: "img-1",
      name: "concept.png",
      kind: "image",
      size: 2048,
      mimeType: "image/png",
    });
    expect(JSON.stringify(meta)).not.toContain("data:image");
  });

  it("formats sizes without pretending a file is smaller", () => {
    expect(formatAttachmentBytes(12)).toBe("12 B");
    expect(formatAttachmentBytes(2048)).toBe("2.0 KB");
    expect(formatAttachmentBytes(3 * 1024 * 1024)).toBe("3.0 MB");
  });
});
