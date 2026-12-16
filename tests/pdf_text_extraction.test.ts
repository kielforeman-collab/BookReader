import { describe, expect, it } from "vitest";
import {
  buildStitchedPdfSentences,
  splitParagraphKeepOffsets,
  type PdfLine,
} from "../src/components/pdf_viewer";

function makeLine(
  text: string,
  page = 1,
  y = 0.1,
  paraBreakBefore = false,
): PdfLine {
  return {
    page,
    text,
    x: 0.1,
    y,
    w: 0.8,
    h: 0.02,
    paraBreakBefore,
  };
}

describe("pdf_viewer de-hyphenation and sentence splitting", () => {
  it("de-hyphenates wrapped lines with '-', soft hyphen, and Unicode hyphen including trailing whitespace and accented letters", () => {
    const lines: PdfLine[] = [
      makeLine("This is extra-", 1, 0.1),
      makeLine("ordinary and über\u00AD", 1, 0.13),
      makeLine("raschung with compren\u2010", 1, 0.16),
      makeLine("sión.", 1, 0.19),
      makeLine("Trailing space extra- ", 1, 0.25, true),
      makeLine("ordinary, über\u00AD ", 1, 0.28),
      makeLine("ästhetik, and compren\u2010 ", 1, 0.31),
      makeLine(" sión across a", 1, 0.34),
      makeLine("page-", 1, 0.9),
      makeLine("break.", 2, 0.1),
    ];

    const { sentences, rects } = buildStitchedPdfSentences(lines);
    expect(sentences.map((s) => s.text)).toEqual([
      "This is extraordinary and überraschung with comprensión.",
      "Trailing space extraordinary, überästhetik, and comprensión across a pagebreak.",
    ]);
    expect(sentences[0].paragraph_idx).toBe(0);
    expect(sentences[1].paragraph_idx).toBe(1);
    expect(rects[1].some((r) => r.page === 1)).toBe(true);
    expect(rects[1].some((r) => r.page === 2)).toBe(true);
  });

  it("does not strip standalone dashes, digit prefixes, or hyphens before uppercase words", () => {
    const lines: PdfLine[] = [
      makeLine("Option -", 1, 0.1),
      makeLine("first, 1990-", 1, 0.13),
      makeLine("era, and well-", 1, 0.16),
      makeLine("Known.", 1, 0.19),
    ];

    const { sentences } = buildStitchedPdfSentences(lines);
    expect(sentences.map((s) => s.text)).toEqual([
      "Option - first, 1990- era, and well- Known.",
    ]);
  });

  it("splits sentences ending in years or integers while preserving decimals", () => {
    const yearPara = "It happened in 1999. The next day was calm.";
    const yearParts = splitParagraphKeepOffsets(yearPara);
    expect(yearParts.map((p) => p.text)).toEqual([
      "It happened in 1999.",
      "The next day was calm.",
    ]);
    for (const part of yearParts) {
      expect(yearPara.slice(part.start, part.end)).toBe(part.text);
    }

    const decimalPara = "Pi is 3.14 today. Next.";
    const decimalParts = splitParagraphKeepOffsets(decimalPara);
    expect(decimalParts.map((p) => p.text)).toEqual([
      "Pi is 3.14 today.",
      "Next.",
    ]);
    for (const part of decimalParts) {
      expect(decimalPara.slice(part.start, part.end)).toBe(part.text);
    }

    const versionPara = "Version 2.0.1 is out. Check 42. Done.";
    expect(splitParagraphKeepOffsets(versionPara).map((p) => p.text)).toEqual([
      "Version 2.0.1 is out.",
      "Check 42.",
      "Done.",
    ]);
  });

  it("keeps Dr., U.S., U.K., Ph.D., No., Fig., and Ch. intact while splitting at sentence ends", () => {
    const abbrevPara = "Dr. Smith visited the U.S. embassy in Fig. 2. Then he left.";
    const abbrevParts = splitParagraphKeepOffsets(abbrevPara);
    expect(abbrevParts.map((p) => p.text)).toEqual([
      "Dr. Smith visited the U.S. embassy in Fig. 2.",
      "Then he left.",
    ]);
    for (const part of abbrevParts) {
      expect(abbrevPara.slice(part.start, part.end)).toBe(part.text);
    }

    const moreAbbrevs =
      "Prof. Lee earned a Ph.D. in the U.K. before Ch. 3, No. 5. He said no. She agreed.";
    expect(splitParagraphKeepOffsets(moreAbbrevs).map((p) => p.text)).toEqual([
      "Prof. Lee earned a Ph.D. in the U.K. before Ch. 3, No. 5.",
      "He said no.",
      "She agreed.",
    ]);
  });

  it("produces accurate stitched sentences and offsets for combined PDF lines", () => {
    const lines: PdfLine[] = [
      makeLine("Dr. Smith visited the U.S. embassy in Fig. 2. Then he", 1, 0.1),
      makeLine("left in 1999. Pi is 3.14 today.", 1, 0.13),
    ];

    const { sentences } = buildStitchedPdfSentences(lines);
    expect(sentences.map((s) => s.text)).toEqual([
      "Dr. Smith visited the U.S. embassy in Fig. 2.",
      "Then he left in 1999.",
      "Pi is 3.14 today.",
    ]);
    expect(sentences.map((s) => s.is_paragraph_end)).toEqual([false, false, true]);
  });
});
