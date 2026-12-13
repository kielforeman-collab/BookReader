import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

interface FakePageRecord {
  pageNum: number;
  getPageCount: number;
  cleanupCount: number;
  renderCount: number;
}

interface FakeDocController {
  numPages: number;
  docCleanupCalls: number;
  taskDestroyCalls: number;
  destroyDelayMs: number;
  pages: Map<number, FakePageRecord>;
}

const mockTimeline: string[] = [];
const mockControllers: FakeDocController[] = [];
let nextDocPages = 20;
let nextDestroyDelayMs = 0;

vi.mock("pdfjs-dist/build/pdf.worker.min.mjs?url", () => ({
  default: "mock-pdf-worker.mjs",
}));

vi.mock("pdfjs-dist", () => {
  return {
    GlobalWorkerOptions: { workerSrc: "" },
    Util: {
      transform: (_m1: number[], m2: number[]) => m2,
    },
    getDocument: vi.fn((opts: { url: string }) => {
      mockTimeline.push(`getDocument:${opts.url}`);
      const ctrl: FakeDocController = {
        numPages: nextDocPages,
        docCleanupCalls: 0,
        taskDestroyCalls: 0,
        destroyDelayMs: nextDestroyDelayMs,
        pages: new Map(),
      };
      mockControllers.push(ctrl);

      const getRecord = (p: number): FakePageRecord => {
        let rec = ctrl.pages.get(p);
        if (!rec) {
          rec = { pageNum: p, getPageCount: 0, cleanupCount: 0, renderCount: 0 };
          ctrl.pages.set(p, rec);
        }
        return rec;
      };

      const docProxy = {
        numPages: ctrl.numPages,
        cleanup: vi.fn(async () => {
          ctrl.docCleanupCalls++;
          mockTimeline.push(`doc.cleanup:${opts.url}`);
        }),
        getOutline: vi.fn(async () => null),
        getPage: vi.fn(async (p: number) => {
          const rec = getRecord(p);
          rec.getPageCount++;
          return {
            pageNumber: p,
            getViewport: ({ scale }: { scale: number }) => ({
              width: 600 * scale,
              height: 800 * scale,
              transform: [1, 0, 0, -1, 0, 800 * scale],
            }),
            getTextContent: vi.fn(async () => ({
              items: [
                {
                  str: `Page ${p} first sentence.`,
                  transform: [1, 0, 0, 1, 72, 200],
                  width: 240,
                  height: 14,
                },
              ],
            })),
            render: vi.fn(() => {
              rec.renderCount++;
              return {
                promise: Promise.resolve(),
                cancel: vi.fn(),
              };
            }),
            cleanup: vi.fn(() => {
              rec.cleanupCount++;
            }),
          };
        }),
      };

      return {
        promise: Promise.resolve(docProxy),
        destroy: vi.fn(async () => {
          ctrl.taskDestroyCalls++;
          mockTimeline.push(`task.destroy:start:${opts.url}`);
          if (ctrl.destroyDelayMs > 0) {
            await new Promise((r) => setTimeout(r, ctrl.destroyDelayMs));
          }
          mockTimeline.push(`task.destroy:end:${opts.url}`);
        }),
      };
    }),
  };
});

import { PdfViewer } from "../src/components/pdf_viewer";
import { state } from "../src/state";
import type { BookMeta } from "../src/types";

function makePdfBook(id: string): BookMeta {
  return {
    id,
    title: `Book ${id}`,
    format: "pdf",
    stored_filename: `${id}.pdf`,
    original_filename: `${id}.pdf`,
    added_at: 100,
    last_opened_at: 200,
    current_sentence_idx: 0,
    current_page: 1,
    scroll_y: 0,
    total_sentences: 0,
    total_words: 0,
    pdf_header_ignore_pct: 0.06,
    pdf_footer_ignore_pct: 0.06,
    bookmarks: [],
    cover_filename: `${id}.jpg`,
    folder_id: null,
  };
}

describe("PdfViewer lifecycle, cleanup, and DOM delegation", () => {
  let intersectionCb: ((entries: IntersectionObserverEntry[]) => void) | null = null;
  let origIntersectionObserver: typeof globalThis.IntersectionObserver | undefined;
  let origResizeObserver: typeof globalThis.ResizeObserver | undefined;
  let origGetContext: typeof HTMLCanvasElement.prototype.getContext;

  beforeEach(() => {
    mockTimeline.length = 0;
    mockControllers.length = 0;
    nextDocPages = 20;
    nextDestroyDelayMs = 0;
    intersectionCb = null;

    document.body.innerHTML = `<div id="vp"><div id="host"></div></div>`;
    state.bootstrap = {
      model_ready: true,
      engine_loaded: true,
      language_models: [],
      qwen_model_variant: "1.7b",
      qwen_model_ready: false,
      qwen_device_label: "CPU",
      appdata_dir: "/tmp/app",
      data_dir: "/tmp/data",
      media_base_url: "http://bookmedia.localhost",
      platform: "windows",
      settings: structuredClone(state.settings),
      library: [],
      folders: [],
      pronunciations: [],
      ignore_rules: [],
      voices: [],
      mp3_native_available: true,
      ffmpeg_available: false,
    };
    state.settings.pdf_reflow = false;
    state.pdfMarginsEditing = false;
    state.searchHits = [];
    state.searchFocusedSid = null;
    state.tts.sentence_idx = 0;

    origIntersectionObserver = globalThis.IntersectionObserver;
    origResizeObserver = globalThis.ResizeObserver;
    origGetContext = HTMLCanvasElement.prototype.getContext;

    globalThis.IntersectionObserver = class {
      constructor(cb: (entries: IntersectionObserverEntry[]) => void) {
        intersectionCb = cb;
      }
      observe(): void {}
      disconnect(): void {}
      unobserve(): void {}
      takeRecords(): IntersectionObserverEntry[] {
        return [];
      }
      readonly root = null;
      readonly rootMargin = "";
      readonly thresholds = [];
    } as unknown as typeof IntersectionObserver;

    globalThis.ResizeObserver = class {
      observe(): void {}
      disconnect(): void {}
      unobserve(): void {}
    } as unknown as typeof ResizeObserver;

    HTMLCanvasElement.prototype.getContext = vi.fn(() => ({
      fillStyle: "",
      fillRect: vi.fn(),
    })) as unknown as typeof HTMLCanvasElement.prototype.getContext;
  });

  afterEach(() => {
    if (origIntersectionObserver) {
      globalThis.IntersectionObserver = origIntersectionObserver;
    }
    if (origResizeObserver) {
      globalThis.ResizeObserver = origResizeObserver;
    }
    HTMLCanvasElement.prototype.getContext = origGetContext;
  });

  it("extracts dimensions and text in a single page pass and cleans up every indexed page", async () => {
    const vp = document.getElementById("vp")!;
    const host = document.getElementById("host")!;
    const onSentenceClick = vi.fn();
    const viewer = new PdfViewer(host, vp, onSentenceClick, vi.fn());

    nextDocPages = 12;
    await viewer.mountPdf(makePdfBook("pdf-single-pass"));

    const ctrl = mockControllers[0];
    expect(ctrl.pages.size).toBe(12);
    for (let p = 1; p <= 12; p++) {
      const rec = ctrl.pages.get(p)!;
      expect(rec.getPageCount).toBe(1);
      expect(rec.cleanupCount).toBe(1);
    }
  });

  it("evicts far canvases, cleans up page proxies, clears off-screen highlight DOM, and delegates sentence clicks", async () => {
    const vp = document.getElementById("vp")!;
    const host = document.getElementById("host")!;
    const onSentenceClick = vi.fn();
    const viewer = new PdfViewer(host, vp, onSentenceClick, vi.fn());

    nextDocPages = 22;
    await viewer.mountPdf(makePdfBook("pdf-evict"));
    const ctrl = mockControllers[0];

    expect(intersectionCb).not.toBeNull();
    // Simulate scrolling sequentially through pages 1..20 so >14 canvases get rendered and eviction runs
    for (let p = 1; p <= 20; p++) {
      const card = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="${p}"]`)!;
      intersectionCb!([{ target: card, isIntersecting: true } as unknown as IntersectionObserverEntry]);
      await Promise.resolve();
      await Promise.resolve();
      await new Promise((r) => setTimeout(r, 0));
    }

    // Active sentence is on page 1, so page 1 highlight layer is preserved, while far evicted pages
    // (e.g., page 2..8) have zeroed canvases, cleaned up proxies, and emptied highlight layers.
    const evictedCard = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="3"]`)!;
    const evictedCanvas = evictedCard.querySelector<HTMLCanvasElement>(".pdf-canvas")!;
    const evictedLayer = evictedCard.querySelector<HTMLElement>(".pdf-highlight-layer")!;
    expect(evictedCanvas.width).toBe(0);
    expect(evictedCanvas.height).toBe(0);
    expect(evictedLayer.children.length).toBe(0);
    expect(ctrl.pages.get(3)!.cleanupCount).toBeGreaterThanOrEqual(2);

    // Page 1 holds the active sentence (sid 0), so its highlight layer remains and delegated click works
    const page1Layer = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="1"] .pdf-highlight-layer`)!;
    const rectEl = page1Layer.querySelector<HTMLElement>(".pdf-sent-rect[data-sid]");
    expect(rectEl).not.toBeNull();
    rectEl!.click();
    expect(onSentenceClick).toHaveBeenCalledWith(0);
  });

  it("zeroes canvases and awaits prior task.destroy before opening the next PDF without racy doc.cleanup", async () => {
    const vp = document.getElementById("vp")!;
    const host = document.getElementById("host")!;
    const viewer = new PdfViewer(host, vp, vi.fn(), vi.fn());

    nextDocPages = 4;
    nextDestroyDelayMs = 25;
    await viewer.mountPdf(makePdfBook("pdf-first"));

    const firstCard = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="1"]`)!;
    intersectionCb!([{ target: firstCard, isIntersecting: true } as unknown as IntersectionObserverEntry]);
    await new Promise((r) => setTimeout(r, 10));

    const firstCanvas = firstCard.querySelector<HTMLCanvasElement>(".pdf-canvas")!;
    expect(firstCanvas.width).toBeGreaterThan(0);

    nextDestroyDelayMs = 0;
    await viewer.mountPdf(makePdfBook("pdf-second"));

    // First canvas must have been zeroed before DOM removal
    expect(firstCanvas.width).toBe(0);
    expect(firstCanvas.height).toBe(0);

    // First task must have finished destroying BEFORE second getDocument started, and doc.cleanup was not raced
    expect(mockControllers[0].taskDestroyCalls).toBe(1);
    expect(mockControllers[0].docCleanupCalls).toBe(0);

    const endDestroyIdx = mockTimeline.indexOf("task.destroy:end:http://bookmedia.localhost/book/pdf-first");
    const secondGetDocIdx = mockTimeline.indexOf("getDocument:http://bookmedia.localhost/book/pdf-second");
    expect(endDestroyIdx).toBeGreaterThan(-1);
    expect(secondGetDocIdx).toBeGreaterThan(endDestroyIdx);
  });

  it("prunes previously protected off-screen highlight DOM once playback moves to a distant page", async () => {
    const vp = document.getElementById("vp")!;
    const host = document.getElementById("host")!;
    const viewer = new PdfViewer(host, vp, vi.fn(), vi.fn());

    nextDocPages = 24;
    await viewer.mountPdf(makePdfBook("pdf-prune-highlights"));

    // Scroll sequentially through pages 1..20 while active sentence is on page 1:
    // Page 1 gets evicted from renderedPages, yet its highlight layer stays protected while active.
    // Pages 22..24 remain unrendered (loop only goes to 20, which pre-renders 21).
    for (let p = 1; p <= 20; p++) {
      const card = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="${p}"]`)!;
      intersectionCb!([{ target: card, isIntersecting: true } as unknown as IntersectionObserverEntry]);
      await Promise.resolve();
      await Promise.resolve();
      await new Promise((r) => setTimeout(r, 0));
    }

    const page1Layer = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="1"] .pdf-highlight-layer`)!;
    expect(page1Layer.children.length).toBeGreaterThan(0);

    // Also simulate playback moving through unrendered page 23 (sid 22) then settling on page 19 (sid 18):
    // page 1 (evicted, no longer active) and page 23 (unrendered, no longer active) must both be pruned.
    viewer.syncHighlight(22);
    const page23Layer = host.querySelector<HTMLElement>(`.pdf-page-card[data-page="23"] .pdf-highlight-layer`)!;
    expect(page23Layer.children.length).toBeGreaterThan(0);

    viewer.syncHighlight(18);
    expect(page1Layer.children.length).toBe(0);
    expect(page23Layer.children.length).toBe(0);
    expect(viewer.getActiveElement()).not.toBeNull();
    expect(viewer.getActiveElement()?.dataset.sid).toBe("18");
  });
});
