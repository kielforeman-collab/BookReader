import { tr } from "../i18n";
import { invoke } from "../tauri_bridge";
import * as pdfjsLib from "pdfjs-dist";
import pdfWorkerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import { isAndroidPlatform, notify, persistSettings, state } from "../state";
import type { BookMeta, SentenceItem, TocEntry } from "../types";
import { escapeHtml } from "./sidebar";

pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;

export interface RectNorm {
  page: number;
  x: number;
  y: number;
  w: number;
  h: number;
}

interface PdfSpan {
  page: number;
  text: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface PdfLine {
  page: number;
  text: string;
  x: number;
  y: number;
  w: number;
  h: number;
  paraBreakBefore: boolean;
}

export function computePdfCoverViewportScale(
  pageWidth: number,
  pageHeight: number,
  maxEdgePx = 400,
): number {
  if (!Number.isFinite(pageWidth) || !Number.isFinite(pageHeight) || pageWidth <= 0 || pageHeight <= 0) {
    return 1;
  }
  const longest = Math.max(pageWidth, pageHeight);
  const raw = maxEdgePx / longest;
  return Math.max(0.1, Math.min(2.0, raw));
}

function canvasToBlob(
  canvas: HTMLCanvasElement,
  mime: string,
  quality?: number,
): Promise<Blob | null> {
  if (typeof canvas.toBlob !== "function") {
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    try {
      canvas.toBlob((blob) => resolve(blob), mime, quality);
    } catch {
      resolve(null);
    }
  });
}

export async function encodeCanvasToCoverBytes(canvas: HTMLCanvasElement): Promise<Uint8Array | null> {
  const blob =
    (await canvasToBlob(canvas, "image/jpeg", 0.85)) ??
    (await canvasToBlob(canvas, "image/png"));
  if (!blob || blob.size <= 0) {
    return null;
  }
  const buf = await blob.arrayBuffer();
  return buf.byteLength > 0 ? new Uint8Array(buf) : null;
}

async function renderAndSavePdfPage1Cover(
  doc: pdfjsLib.PDFDocumentProxy,
  book: BookMeta,
  maxEdgePx: number,
  isCancelled: () => boolean,
  onTaskChange?: (task: pdfjsLib.RenderTask | null) => void,
): Promise<BookMeta | null> {
  if (book.cover_filename || doc.numPages < 1 || isCancelled()) {
    return null;
  }

  const canvas = document.createElement("canvas");
  let page: pdfjsLib.PDFPageProxy | null = null;
  try {
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;

    page = await doc.getPage(1);
    if (isCancelled()) return null;

    const baseVp = page.getViewport({ scale: 1.0 });
    const scale = computePdfCoverViewportScale(baseVp.width, baseVp.height, maxEdgePx);
    const vp = page.getViewport({ scale });

    canvas.width = Math.max(1, Math.round(vp.width));
    canvas.height = Math.max(1, Math.round(vp.height));

    // Paint solid white background so transparent PDFs render cleanly without dark-invert or black JPEG backgrounds
    ctx.fillStyle = "#ffffff";
    ctx.fillRect(0, 0, canvas.width, canvas.height);

    const task = page.render({ canvasContext: ctx, canvas, viewport: vp });
    onTaskChange?.(task);
    try {
      await task.promise;
    } catch (err: unknown) {
      if (
        (err instanceof Error && err.name === "RenderingCancelledException") ||
        isCancelled()
      ) {
        return null;
      }
      throw err;
    } finally {
      onTaskChange?.(null);
    }

    if (isCancelled()) return null;
    const bytes = await encodeCanvasToCoverBytes(canvas);
    if (!bytes || bytes.byteLength === 0 || isCancelled()) {
      return null;
    }

    const updated = await invoke<BookMeta>("save_book_cover", {
      bookId: book.id,
      bytes: Array.from(bytes),
    });
    book.cover_filename = updated.cover_filename;
    if (state.activeBook?.id === book.id) {
      state.activeBook = { ...state.activeBook, cover_filename: updated.cover_filename };
    }
    state.library = state.library.map((item) =>
      item.id === book.id ? { ...item, cover_filename: updated.cover_filename } : item,
    );
    return updated;
  } finally {
    try {
      page?.cleanup();
    } catch {
      // Ignore cleanup errors on already-destroyed pages
    }
    canvas.width = 0;
    canvas.height = 0;
  }
}

export async function generateAndSavePdfCover(
  book: BookMeta,
  isCancelled?: () => boolean,
): Promise<BookMeta | null> {
  if (book.format !== "pdf" || book.cover_filename || isCancelled?.()) {
    return null;
  }

  const probeCanvas = document.createElement("canvas");
  let has2dContext = false;
  try {
    has2dContext = Boolean(probeCanvas.getContext("2d"));
  } catch {
    has2dContext = false;
  } finally {
    probeCanvas.width = 0;
    probeCanvas.height = 0;
  }
  if (!has2dContext) {
    return null;
  }

  const mediaBase = (state.bootstrap?.media_base_url ?? "http://bookmedia.localhost").replace(
    /\/+$/,
    "",
  );
  const url = `${mediaBase}/book/${encodeURIComponent(book.id)}`;
  const task = pdfjsLib.getDocument({
    url,
    disableAutoFetch: true,
    disableStream: true,
  });
  let doc: pdfjsLib.PDFDocumentProxy | null = null;
  let activeRenderTask: pdfjsLib.RenderTask | null = null;

  try {
    doc = await task.promise;
    if (isCancelled?.()) {
      return null;
    }
    return await renderAndSavePdfPage1Cover(
      doc,
      book,
      360,
      () => Boolean(isCancelled?.()),
      (renderTask) => {
        activeRenderTask = renderTask;
      },
    );
  } catch (err) {
    if (!isCancelled?.()) {
      console.warn("Failed generating background PDF Page 1 cover:", err);
    }
    return null;
  } finally {
    if (activeRenderTask) {
      try {
        (activeRenderTask as pdfjsLib.RenderTask).cancel();
      } catch {
        // Ignore cancellation errors on settled render tasks
      }
    }
    if (doc) {
      try {
        await doc.cleanup();
      } catch {
        // Ignore document cleanup errors
      }
    }
    try {
      await task.destroy();
    } catch {
      // Ignore task destroy errors
    }
  }
}

export class PdfViewer {
  private container: HTMLElement;
  private viewport: HTMLElement;
  private onSentenceClick: (sid: number) => void;
  private onSentencesExtracted: (
    bookId: string,
    sentences: SentenceItem[],
    toc: TocEntry[],
    cursorIdx: number,
    preserving: boolean,
  ) => void | Promise<void>;

  private pdfDoc: pdfjsLib.PDFDocumentProxy | null = null;
  private loadingTask: pdfjsLib.PDFDocumentLoadingTask | null = null;
  private currentBook: BookMeta | null = null;
  private pageWraps: Map<number, HTMLElement> = new Map();
  private renderedPages: Set<number> = new Set();
  private renderingPages: Set<number> = new Set();
  private observer: IntersectionObserver | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private lastViewportWidth = 0;
  private resizeTimer: number | undefined;
  private sentenceRects: RectNorm[][] = [];
  private extractedSentences: SentenceItem[] = [];
  private pageSentences: Map<number, number[]> = new Map();
  private pageRectEls: Map<number, Array<{ sid: number; el: HTMLElement; isFirst: boolean }>> =
    new Map();
  private reflowSentElements: Map<number, HTMLElement> = new Map();
  private reflowHighlightedSearchEls: Set<HTMLElement> = new Set();
  private reflowActive = false;
  private activeSid = -1;
  private prevSearchFocusedSid: number | null = null;
  private basePageDimensions: Array<{ width: number; height: number }> = [];
  private zoomTimer: number | undefined;
  private mountGeneration = 0;
  private extractGeneration = 0;
  private renderGeneration = 0;
  private activeRenderTasks: Map<number, pdfjsLib.RenderTask> = new Map();
  private inFlightRenders: Map<number, Promise<void>> = new Map();
  private renderedPageProxies: Map<number, pdfjsLib.PDFPageProxy> = new Map();
  private activeCoverTask: pdfjsLib.RenderTask | null = null;
  private pendingDestroy: Promise<void> = Promise.resolve();
  private hadSearchHighlights = false;

  constructor(
    container: HTMLElement,
    viewport: HTMLElement,
    onSentenceClick: (sid: number) => void,
    onSentencesExtracted: (
      bookId: string,
      sentences: SentenceItem[],
      toc: TocEntry[],
      cursorIdx: number,
      preserving: boolean,
    ) => void | Promise<void>,
  ) {
    this.container = container;
    this.viewport = viewport;
    this.onSentenceClick = onSentenceClick;
    this.onSentencesExtracted = onSentencesExtracted;
  }

  private releaseAllCanvases(): void {
    this.container.querySelectorAll<HTMLCanvasElement>("canvas").forEach((canvas) => {
      canvas.width = 0;
      canvas.height = 0;
    });
  }

  public clear(): void {
    this.mountGeneration++;
    this.extractGeneration++;
    if (this.zoomTimer !== undefined) {
      window.clearTimeout(this.zoomTimer);
      this.zoomTimer = undefined;
    }
    if (this.resizeTimer !== undefined) {
      window.clearTimeout(this.resizeTimer);
      this.resizeTimer = undefined;
    }
    this.cancelActiveRenders();
    this.inFlightRenders.clear();
    if (this.activeCoverTask) {
      try {
        this.activeCoverTask.cancel();
      } catch {
        // Ignore cancellation errors on cover render tasks that already settled
      }
      this.activeCoverTask = null;
    }
    this.observer?.disconnect();
    this.observer = null;
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
    this.lastViewportWidth = 0;
    this.releaseAllCanvases();
    const task = this.loadingTask;
    const doc = this.pdfDoc;
    this.pdfDoc = null;
    this.loadingTask = null;
    if (task || doc) {
      this.pendingDestroy = this.pendingDestroy
        .catch(() => {})
        .then(async () => {
          if (task) {
            await task.destroy().catch(() => {});
          } else if (doc) {
            await doc.cleanup().catch(() => {});
          }
        });
    }
    this.currentBook = null;
    this.pageWraps.clear();
    this.sentenceRects = [];
    this.extractedSentences = [];
    this.pageSentences.clear();
    this.pageRectEls.clear();
    this.reflowSentElements.clear();
    this.reflowHighlightedSearchEls.clear();
    this.reflowActive = false;
    this.basePageDimensions = [];
    this.activeSid = -1;
    this.prevSearchFocusedSid = null;
    this.hadSearchHighlights = false;
    this.container.innerHTML = "";
  }

  public async clearAsync(): Promise<void> {
    this.clear();
    await this.pendingDestroy;
  }

  public async mountPdf(
    book: BookMeta,
    onProgress?: (msg: string) => void,
  ): Promise<void> {
    this.clear();
    const mountGen = this.mountGeneration;
    const extractGen = this.extractGeneration;
    this.currentBook = book;

    this.container.innerHTML = `
      <div class="pdf-loading-card">
        <span class="loading-spinner" aria-hidden="true"></span>
        <span id="pdf-loading-msg">${escapeHtml(tr("pdf_loading_restore"))}</span>
      </div>
    `;
    const loadingMsgEl = this.container.querySelector<HTMLElement>("#pdf-loading-msg");
    const reportProgress = (msg: string) => {
      if (mountGen !== this.mountGeneration) return;
      if (loadingMsgEl) loadingMsgEl.textContent = msg;
      onProgress?.(msg);
    };

    reportProgress(tr("pdf_opening"));
    await this.pendingDestroy;
    if (mountGen !== this.mountGeneration) return;

    const mediaBase = state.bootstrap?.media_base_url ?? "http://bookmedia.localhost";
    const url = `${mediaBase}/book/${book.id}`;
    const task = pdfjsLib.getDocument({ url });
    this.loadingTask = task;
    let doc: pdfjsLib.PDFDocumentProxy;
    try {
      doc = await task.promise;
    } catch (err) {
      if (mountGen !== this.mountGeneration) {
        return;
      }
      throw err;
    }
    if (mountGen !== this.mountGeneration) {
      void task.destroy().catch(() => {});
      return;
    }
    this.pdfDoc = doc;

    const extracted = await this.extractSentencesData(false, mountGen, extractGen, true, reportProgress);
    if (!extracted || mountGen !== this.mountGeneration || this.pdfDoc !== doc) return;
    this.basePageDimensions = extracted.baseDimensions;

    reportProgress(tr("pdf_jumping_position"));
    this.sentenceRects = extracted.rects;
    this.extractedSentences = extracted.sentences;
    this.pageSentences = extracted.pageSentences;
    this.reflowActive = Boolean(state.settings.pdf_reflow && !state.pdfMarginsEditing);
    if (this.reflowActive) {
      this.buildReflowDom();
    } else {
      this.buildDomSkeleton();
    }
    this.activeSid = extracted.newCursor;
    this.syncHighlight(extracted.newCursor);
    await this.onSentencesExtracted(
      book.id,
      extracted.sentences,
      extracted.toc,
      extracted.newCursor,
      false,
    );
    if (mountGen !== this.mountGeneration || this.pdfDoc !== doc) return;
    this.syncHighlight(extracted.newCursor);
    this.refreshVisibleHitLayers(extracted.newCursor);
    void this.capturePdfCoverIfNeeded(doc, book, mountGen);

    this.lastViewportWidth = this.viewport.clientWidth;
    if (typeof ResizeObserver !== "undefined") {
      this.resizeObserver?.disconnect();
      this.resizeObserver = new ResizeObserver(() => {
        if (!isAndroidPlatform() || !this.pdfDoc || this.reflowActive || mountGen !== this.mountGeneration) return;
        const w = this.viewport.clientWidth;
        if (w <= 32 || Math.abs(w - this.lastViewportWidth) <= 2) return;
        this.lastViewportWidth = w;
        if (this.resizeTimer !== undefined) window.clearTimeout(this.resizeTimer);
        this.resizeTimer = window.setTimeout(() => {
          if (mountGen === this.mountGeneration && this.pdfDoc && !this.reflowActive) {
            this.rebuildForZoom();
          }
        }, 120);
      });
      this.resizeObserver.observe(this.viewport);
    }
  }

  private getPageScale(baseWidth: number): number {
    const zoom = state.settings.typography.pdf_zoom;
    if (isAndroidPlatform() && window.innerWidth < 600 && this.viewport.clientWidth > 32) {
      const fitScale = Math.min(1, (this.viewport.clientWidth - 20) / Math.max(1, baseWidth));
      return fitScale * zoom;
    }
    return zoom;
  }

  private async capturePdfCoverIfNeeded(
    doc: pdfjsLib.PDFDocumentProxy,
    book: BookMeta,
    mountGen: number,
  ): Promise<void> {
    try {
      await renderAndSavePdfPage1Cover(
        doc,
        book,
        400,
        () => mountGen !== this.mountGeneration || this.pdfDoc !== doc,
        (task) => {
          this.activeCoverTask = task;
        },
      );
    } catch (err) {
      console.warn("Failed generating PDF Page 1 cover:", err);
    }
  }

  public isReflowActive(): boolean {
    return this.reflowActive;
  }

  public getActiveElement(): HTMLElement | null {
    if (this.activeSid < 0) return null;
    if (this.reflowActive) {
      const el = this.reflowSentElements.get(this.activeSid);
      return el && el.isConnected ? el : null;
    }
    const rects = this.sentenceRects[this.activeSid];
    if (!rects || rects.length === 0) return null;
    const entries = this.pageRectEls.get(rects[0].page);
    if (!entries) return null;
    for (const entry of entries) {
      if (entry.sid === this.activeSid && entry.isFirst && entry.el.isConnected) {
        return entry.el;
      }
    }
    return null;
  }

  public getSearchFocusElement(): HTMLElement | null {
    const targetSid = state.searchFocusedSid;
    if (targetSid === null) return null;
    if (this.reflowActive) {
      const el = this.reflowSentElements.get(targetSid);
      return el && el.isConnected ? el : null;
    }
    const rects = this.sentenceRects[targetSid];
    if (!rects || rects.length === 0) return null;
    const entries = this.pageRectEls.get(rects[0].page);
    if (!entries) return null;
    for (const entry of entries) {
      if (entry.sid === targetSid && entry.isFirst && entry.el.isConnected) {
        return entry.el;
      }
    }
    return null;
  }

  public applyReflowTypography(): void {
    const prose = this.container.querySelector<HTMLElement>(".pdf-reflow-prose");
    if (!prose) return;
    const t = state.settings.typography;
    const scaledFont = Math.round(t.font_size * t.pdf_zoom);
    const scaledWidth = Math.round(t.max_width * Math.min(1.55, Math.max(0.85, t.pdf_zoom)));
    prose.style.setProperty("--reader-font-size", `${scaledFont}px`);
    prose.style.setProperty("--reader-line-height", `${t.line_height}`);
    prose.style.setProperty("--reader-max-width", `${scaledWidth}px`);
  }

  public setReflowMode(enabled: boolean): void {
    if (!this.pdfDoc || !this.currentBook || this.reflowActive === enabled) return;
    this.reflowActive = enabled;
    if (enabled) {
      this.buildReflowDom();
    } else {
      this.buildDomSkeleton();
    }
    this.syncHighlight(this.activeSid);
    if (!enabled) {
      this.refreshVisibleHitLayers(this.activeSid);
    }
  }

  private buildReflowDom(): void {
    if (!this.pdfDoc || !this.currentBook) return;
    this.cancelActiveRenders();
    this.observer?.disconnect();
    this.observer = null;
    this.pageWraps.clear();
    this.pageRectEls.clear();
    this.reflowSentElements.clear();
    this.reflowHighlightedSearchEls.clear();
    this.releaseAllCanvases();
    this.container.innerHTML = "";

    const article = document.createElement("article");
    article.className = "br-prose pdf-reflow-prose";

    if (this.extractedSentences.length === 0) {
      article.innerHTML = `<p>${escapeHtml(tr("pdf_no_text"))}</p>`;
    } else {
      const totalPages = this.pdfDoc.numPages;
      const byPage = new Map<number, SentenceItem[]>();
      for (const s of this.extractedSentences) {
        const p = s.page ?? 1;
        let arr = byPage.get(p);
        if (!arr) {
          arr = [];
          byPage.set(p, arr);
        }
        arr.push(s);
      }

      const pages = Array.from(byPage.keys()).sort((a, b) => a - b);
      const blocksHtml: string[] = [];
      for (const p of pages) {
        const pageSents = byPage.get(p)!;
        const paras: SentenceItem[][] = [];
        let curPara: SentenceItem[] = [];
        let curParaIdx: number | null = null;
        for (const s of pageSents) {
          if (curPara.length === 0 || s.paragraph_idx === curParaIdx) {
            curPara.push(s);
            curParaIdx = s.paragraph_idx;
          } else {
            paras.push(curPara);
            curPara = [s];
            curParaIdx = s.paragraph_idx;
          }
        }
        if (curPara.length > 0) paras.push(curPara);

        const paraHtml = paras
          .map(
            (group) =>
              `<p>${group
                .map((s) => `<span class="br-sent" data-sid="${s.id}">${escapeHtml(s.text)}</span>`)
                .join(" ")}</p>`,
          )
          .join("\n");

        const sep =
          totalPages > 1
            ? `<div class="pdf-reflow-page-sep">${escapeHtml(tr("pdf_page_sep", { page: p }))}</div>`
            : "";
        blocksHtml.push(
          `<section class="pdf-reflow-page-block" data-page="${p}">${sep}${paraHtml}</section>`,
        );
      }
      article.innerHTML = blocksHtml.join("\n");
    }

    article.querySelectorAll<HTMLElement>(".br-sent").forEach((el) => {
      const sid = Number(el.dataset.sid);
      if (Number.isFinite(sid) && !this.reflowSentElements.has(sid)) {
        this.reflowSentElements.set(sid, el);
      }
    });

    article.addEventListener("click", (e) => {
      const span = (e.target as HTMLElement | null)?.closest<HTMLElement>(".br-sent");
      if (!span) return;
      const sid = Number(span.dataset.sid);
      if (Number.isFinite(sid)) {
        this.onSentenceClick(sid);
      }
    });

    this.container.appendChild(article);
    this.applyReflowTypography();
  }

  public rebuildForZoom(): void {
    if (!this.pdfDoc || !this.currentBook) return;
    if (this.reflowActive) {
      this.applyReflowTypography();
      return;
    }

    const maxBefore = Math.max(1, this.viewport.scrollHeight - this.viewport.clientHeight);
    const scrollFrac = this.viewport.scrollTop / maxBefore;

    this.pageWraps.forEach((card, pageNum) => {
      const base = this.basePageDimensions[pageNum - 1] ?? { width: 700, height: 950 };
      const scale = this.getPageScale(base.width);
      const w = Math.round(base.width * scale);
      const h = Math.round(base.height * scale);
      card.style.width = `${w}px`;
      card.style.height = `${h}px`;
      const canvas = card.querySelector<HTMLCanvasElement>(".pdf-canvas");
      if (canvas && canvas.width > 0) {
        canvas.style.width = `${w}px`;
        canvas.style.height = `${h}px`;
      }
    });

    const maxAfter = Math.max(1, this.viewport.scrollHeight - this.viewport.clientHeight);
    this.viewport.scrollTop = Math.round(scrollFrac * maxAfter);

    this.cancelActiveRenders();

    if (this.zoomTimer !== undefined) window.clearTimeout(this.zoomTimer);
    this.zoomTimer = window.setTimeout(() => {
      this.renderVisiblePages();
    }, 95);
  }

  public syncDarkInvert(): void {
    if (this.reflowActive) return;
    this.pageWraps.forEach((card) =>
      card.classList.toggle("dark-invert", state.settings.pdf_invert_dark),
    );
  }

  private renderVisiblePages(): void {
    if (!this.pdfDoc || this.reflowActive) return;
    const vpRect = this.viewport.getBoundingClientRect();
    const margin = 700;
    this.pageWraps.forEach((card, p) => {
      const r = card.getBoundingClientRect();
      if (r.bottom >= vpRect.top - margin && r.top <= vpRect.bottom + margin) {
        void this.renderPageCanvas(p);
      }
    });
  }

  public refreshMarginOverlayUI(): void {
    if (!this.currentBook || this.reflowActive) return;
    this.renderMarginControlsBar();
    this.syncCurtainPositions();
  }

  private buildDomSkeleton(): void {
    if (!this.pdfDoc || !this.currentBook) return;
    this.cancelActiveRenders();
    this.observer?.disconnect();
    this.pageWraps.clear();
    this.pageRectEls.clear();
    this.reflowSentElements.clear();
    this.reflowHighlightedSearchEls.clear();
    this.lastViewportWidth = this.viewport.clientWidth;

    this.releaseAllCanvases();
    this.container.innerHTML = "";

    const controlsBar = document.createElement("div");
    controlsBar.id = "pdf-controls-anchor";
    this.container.appendChild(controlsBar);
    this.renderMarginControlsBar();

    const stack = document.createElement("div");
    stack.className = "pdf-stack";
    this.container.appendChild(stack);

    for (let p = 1; p <= this.pdfDoc.numPages; p++) {
      const base = this.basePageDimensions[p - 1] ?? { width: 700, height: 950 };
      const scale = this.getPageScale(base.width);
      const wrap = document.createElement("div");
      wrap.className = "pdf-page-wrap";

      const card = document.createElement("div");
      card.className = state.settings.pdf_invert_dark
        ? "pdf-page-card dark-invert"
        : "pdf-page-card";
      card.style.width = `${Math.round(base.width * scale)}px`;
      card.style.height = `${Math.round(base.height * scale)}px`;
      card.dataset.page = String(p);

      const canvas = document.createElement("canvas");
      canvas.className = "pdf-canvas";
      card.appendChild(canvas);

      const hlLayer = document.createElement("div");
      hlLayer.className = "pdf-highlight-layer";
      card.appendChild(hlLayer);

      const topCurtain = document.createElement("div");
      topCurtain.className = "ignore-curtain top";
      topCurtain.innerHTML = `
        <div class="ignore-handle" data-edge="top" style="touch-action:none;">
          <div class="ignore-line"></div>
          <span class="ignore-pill">${escapeHtml(tr("pdf_header_label"))}</span>
        </div>
      `;
      card.appendChild(topCurtain);

      const botCurtain = document.createElement("div");
      botCurtain.className = "ignore-curtain bottom";
      botCurtain.innerHTML = `
        <div class="ignore-handle" data-edge="bottom" style="touch-action:none;">
          <div class="ignore-line"></div>
          <span class="ignore-pill">${escapeHtml(tr("pdf_footer_label"))}</span>
        </div>
      `;
      card.appendChild(botCurtain);

      const badge = document.createElement("div");
      badge.className = "pdf-page-badge";
      badge.textContent = String(p);

      wrap.appendChild(card);
      wrap.appendChild(badge);
      stack.appendChild(wrap);
      this.pageWraps.set(p, card);
    }

    stack.addEventListener("click", (e) => {
      const rect = (e.target as HTMLElement | null)?.closest<HTMLElement>(".pdf-sent-rect[data-sid]");
      if (!rect) return;
      const sid = Number(rect.dataset.sid);
      if (Number.isFinite(sid)) {
        e.stopPropagation();
        this.onSentenceClick(sid);
      }
    });

    stack.addEventListener("pointerdown", (e) => {
      if (!state.pdfMarginsEditing || !this.currentBook) return;
      const handle = (e.target as HTMLElement | null)?.closest<HTMLElement>(".ignore-handle[data-edge]");
      if (!handle) return;
      const card = handle.closest<HTMLElement>(".pdf-page-card");
      if (!card) return;
      const edge: "top" | "bottom" = handle.dataset.edge === "top" ? "top" : "bottom";
      this.startCurtainDrag(e, handle, card, edge);
    });

    this.syncCurtainPositions();

    this.observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            const p = Number((entry.target as HTMLElement).dataset.page);
            if (Number.isFinite(p)) {
              void this.renderPageCanvas(p);
              if (p > 1) void this.renderPageCanvas(p - 1);
              if (this.pdfDoc && p < this.pdfDoc.numPages) void this.renderPageCanvas(p + 1);
            }
          }
        }
      },
      { root: this.viewport, rootMargin: "700px 0px" },
    );

    this.pageWraps.forEach((card) => this.observer?.observe(card));
  }

  private renderMarginControlsBar(): void {
    const anchor = this.container.querySelector<HTMLElement>("#pdf-controls-anchor");
    if (!anchor || !this.currentBook) return;

    if (!state.pdfMarginsEditing) {
      anchor.innerHTML = "";
      return;
    }

    const headerPct = Math.round(this.currentBook.pdf_header_ignore_pct * 100);
    const footerPct = Math.round(this.currentBook.pdf_footer_ignore_pct * 100);

    anchor.innerHTML = `
      <div class="pdf-toolbar-strip" style="flex-wrap:wrap;border-radius:12px;">
        <span><strong>${escapeHtml(tr("pdf_margins_drag_hint"))}</strong></span>
        <span>${escapeHtml(tr("pdf_margins_top"))} <strong id="lbl-hdr-pct">${headerPct}%</strong></span>
        <span>${escapeHtml(tr("pdf_margins_bottom"))} <strong id="lbl-ftr-pct">${footerPct}%</strong></span>
        <label class="checkbox-label" style="font-size:12px;">
          <input type="checkbox" id="chk-keep-blur" ${state.settings.keep_blur_visible ? "checked" : ""}/>
          ${escapeHtml(tr("pdf_margins_keep_blur"))}
        </label>
        <button class="chip" id="btn-save-default-margins">${escapeHtml(tr("pdf_margins_save_default"))}</button>
        <button class="btn-primary" style="padding:4px 10px;font-size:12px;" id="btn-margins-done">${escapeHtml(tr("common_done"))}</button>
      </div>
    `;

    anchor.querySelector<HTMLInputElement>("#chk-keep-blur")?.addEventListener("change", (e) => {
      const checked = (e.target as HTMLInputElement).checked;
      void persistSettings({ keep_blur_visible: checked }).then(() => {
        this.syncCurtainPositions();
      });
    });

    anchor.querySelector("#btn-save-default-margins")?.addEventListener("click", async () => {
      if (!this.currentBook) return;
      await persistSettings({
        default_pdf_header_ignore_pct: this.currentBook.pdf_header_ignore_pct,
        default_pdf_footer_ignore_pct: this.currentBook.pdf_footer_ignore_pct,
      });
    });

    anchor.querySelector("#btn-margins-done")?.addEventListener("click", () => {
      state.pdfMarginsEditing = false;
      this.refreshMarginOverlayUI();
      notify();
    });
  }

  private startCurtainDrag(
    e: PointerEvent,
    handle: HTMLElement,
    card: HTMLElement,
    edge: "top" | "bottom",
  ): void {
    e.preventDefault();
    e.stopPropagation();
    handle.setPointerCapture(e.pointerId);

    const onMove = (ev: PointerEvent) => {
      if (!this.currentBook) return;
      const rect = card.getBoundingClientRect();
      if (rect.height <= 0) return;
      const relY = Math.max(0, Math.min(rect.height, ev.clientY - rect.top));
      if (edge === "top") {
        const maxTop = Math.max(0.02, 0.94 - this.currentBook.pdf_footer_ignore_pct);
        this.currentBook.pdf_header_ignore_pct = Math.max(
          0,
          Math.min(Math.min(0.45, maxTop), relY / rect.height),
        );
      } else {
        const maxBot = Math.max(0.02, 0.94 - this.currentBook.pdf_header_ignore_pct);
        const fromBot = (rect.height - relY) / rect.height;
        this.currentBook.pdf_footer_ignore_pct = Math.max(
          0,
          Math.min(Math.min(0.45, maxBot), fromBot),
        );
      }
      this.syncCurtainPositions();
    };

    const onUp = async () => {
      handle.removeEventListener("pointermove", onMove);
      handle.removeEventListener("pointerup", onUp);
      handle.removeEventListener("pointercancel", onUp);
      const book = this.currentBook;
      if (!book) return;
      const bookId = book.id;
      const mountGen = this.mountGeneration;
      try {
        const updated = await invoke<BookMeta>("update_pdf_margins", {
          bookId,
          headerPct: book.pdf_header_ignore_pct,
          footerPct: book.pdf_footer_ignore_pct,
        });
        if (mountGen !== this.mountGeneration || this.currentBook?.id !== bookId) return;
        this.currentBook = updated;
        state.activeBook = updated;
        await this.extractAllSentences(true);
        if (mountGen !== this.mountGeneration || this.currentBook?.id !== bookId) return;
        this.syncHighlight(state.tts.sentence_idx);
      } catch (err) {
        console.error("Failed updating PDF margins:", err);
      }
    };

    handle.addEventListener("pointermove", onMove);
    handle.addEventListener("pointerup", onUp);
    handle.addEventListener("pointercancel", onUp);
  }

  private syncCurtainPositions(): void {
    if (!this.currentBook) return;
    const hdr = this.currentBook.pdf_header_ignore_pct;
    const ftr = this.currentBook.pdf_footer_ignore_pct;
    const editing = state.pdfMarginsEditing;
    const showBlur = editing || state.settings.keep_blur_visible;

    const lblH = this.container.querySelector("#lbl-hdr-pct");
    const lblF = this.container.querySelector("#lbl-ftr-pct");
    if (lblH) lblH.textContent = `${Math.round(hdr * 100)}%`;
    if (lblF) lblF.textContent = `${Math.round(ftr * 100)}%`;

    this.pageWraps.forEach((card) => {
      const topC = card.querySelector<HTMLElement>(".ignore-curtain.top");
      const botC = card.querySelector<HTMLElement>(".ignore-curtain.bottom");
      if (topC) {
        topC.style.display = showBlur && (editing || hdr > 0.002) ? "block" : "none";
        topC.style.height = `${(hdr * 100).toFixed(2)}%`;
        const h = topC.querySelector<HTMLElement>(".ignore-handle");
        const pill = topC.querySelector<HTMLElement>(".ignore-pill");
        if (h) h.style.display = editing ? "flex" : "none";
        if (pill) pill.textContent = `${tr("pdf_header_label")} ${Math.round(hdr * 100)}%`;
      }
      if (botC) {
        botC.style.display = showBlur && (editing || ftr > 0.002) ? "block" : "none";
        botC.style.height = `${(ftr * 100).toFixed(2)}%`;
        const h = botC.querySelector<HTMLElement>(".ignore-handle");
        const pill = botC.querySelector<HTMLElement>(".ignore-pill");
        if (h) h.style.display = editing ? "flex" : "none";
        if (pill) pill.textContent = `${tr("pdf_footer_label")} ${Math.round(ftr * 100)}%`;
      }
    });
  }

  private cancelActiveRenders(): void {
    this.renderGeneration++;
    for (const task of this.activeRenderTasks.values()) {
      try {
        task.cancel();
      } catch {
        // Ignore cancellation errors on tasks that already settled
      }
    }
    this.activeRenderTasks.clear();
    this.renderedPages.clear();
    this.renderingPages.clear();
    for (const proxy of this.renderedPageProxies.values()) {
      try {
        proxy.cleanup();
      } catch {
        // Ignore cleanup errors on already-destroyed pages
      }
    }
    this.renderedPageProxies.clear();
  }

  private async renderPageCanvas(pageNum: number): Promise<void> {
    const doc = this.pdfDoc;
    if (!doc || this.renderedPages.has(pageNum) || this.renderingPages.has(pageNum)) {
      return;
    }

    const gen = this.renderGeneration;
    const prev = this.inFlightRenders.get(pageNum);
    this.renderingPages.add(pageNum);

    let work!: Promise<void>;
    work = (async () => {
      let page: pdfjsLib.PDFPageProxy | null = null;
      let storedProxy = false;
      try {
        if (prev) {
          await prev.catch(() => {});
        }
        if (gen !== this.renderGeneration || this.pdfDoc !== doc) return;

        const card = this.pageWraps.get(pageNum);
        if (!card) return;

        page = await doc.getPage(pageNum);
        if (gen !== this.renderGeneration || this.pdfDoc !== doc) return;

        const base = this.basePageDimensions[pageNum - 1] ?? { width: 700, height: 950 };
        const scale = this.getPageScale(base.width);
        const dpr = Math.min(window.devicePixelRatio || 1, 2);
        const vp = page.getViewport({ scale: scale * dpr });
        const cssVp = page.getViewport({ scale });

        const canvas = card.querySelector<HTMLCanvasElement>(".pdf-canvas");
        if (!canvas) return;
        canvas.width = Math.floor(vp.width);
        canvas.height = Math.floor(vp.height);
        canvas.style.width = `${Math.round(cssVp.width)}px`;
        canvas.style.height = `${Math.round(cssVp.height)}px`;

        const ctx = canvas.getContext("2d");
        if (!ctx) return;

        const task = page.render({ canvasContext: ctx, canvas, viewport: vp });
        this.activeRenderTasks.set(pageNum, task);
        try {
          await task.promise;
        } catch (err: unknown) {
          if (
            (err instanceof Error && err.name === "RenderingCancelledException") ||
            gen !== this.renderGeneration
          ) {
            return;
          }
          throw err;
        } finally {
          if (this.activeRenderTasks.get(pageNum) === task) {
            this.activeRenderTasks.delete(pageNum);
          }
        }

        if (gen !== this.renderGeneration || this.pdfDoc !== doc) return;
        this.renderedPages.add(pageNum);
        this.renderedPageProxies.set(pageNum, page);
        storedProxy = true;
        this.renderPageHighlights(pageNum);
        this.evictFarRenderedPages(pageNum);
      } finally {
        if (page && !storedProxy) {
          try {
            page.cleanup();
          } catch {
            // Ignore cleanup errors on already-destroyed pages
          }
        }
        if (gen === this.renderGeneration) {
          this.renderingPages.delete(pageNum);
        }
        if (this.inFlightRenders.get(pageNum) === work) {
          this.inFlightRenders.delete(pageNum);
        }
      }
    })();

    this.inFlightRenders.set(pageNum, work);
    await work;
  }

  private pruneOffscreenHighlightLayers(): void {
    const protectedPages = new Set<number>();
    if (this.activeSid >= 0 && this.sentenceRects[this.activeSid]) {
      for (const r of this.sentenceRects[this.activeSid]) {
        protectedPages.add(r.page);
      }
    }
    if (state.searchFocusedSid !== null && this.sentenceRects[state.searchFocusedSid]) {
      for (const r of this.sentenceRects[state.searchFocusedSid]) {
        protectedPages.add(r.page);
      }
    }
    for (const p of Array.from(this.pageRectEls.keys())) {
      if (!this.renderedPages.has(p) && !this.renderingPages.has(p) && !protectedPages.has(p)) {
        const card = this.pageWraps.get(p);
        const layer = card?.querySelector<HTMLElement>(".pdf-highlight-layer");
        if (layer) layer.innerHTML = "";
        this.pageRectEls.delete(p);
      }
    }
  }

  private evictFarRenderedPages(anchorPage: number): void {
    const MAX_RENDERED_CANVASES = 14;
    if (this.renderedPages.size > MAX_RENDERED_CANVASES) {
      const sorted = Array.from(this.renderedPages)
        .filter((p) => !this.renderingPages.has(p) && Math.abs(p - anchorPage) > 4)
        .sort((a, b) => Math.abs(b - anchorPage) - Math.abs(a - anchorPage));
      for (const p of sorted) {
        if (this.renderedPages.size <= MAX_RENDERED_CANVASES) break;
        const card = this.pageWraps.get(p);
        const canvas = card?.querySelector<HTMLCanvasElement>(".pdf-canvas");
        if (canvas) {
          canvas.width = 0;
          canvas.height = 0;
        }
        this.renderedPages.delete(p);
        const proxy = this.renderedPageProxies.get(p);
        if (proxy) {
          try {
            proxy.cleanup();
          } catch {
            // Ignore cleanup errors on already-destroyed pages
          }
          this.renderedPageProxies.delete(p);
        }
      }
    }
    this.pruneOffscreenHighlightLayers();
  }

  private async extractAllSentences(
    preservingPos: boolean,
    onProgress?: (msg: string) => void,
  ): Promise<void> {
    const mountGen = this.mountGeneration;
    const extractGen = ++this.extractGeneration;
    const doc = this.pdfDoc;
    const bookId = this.currentBook?.id;
    if (!doc || !bookId) return;
    const extracted = await this.extractSentencesData(preservingPos, mountGen, extractGen, false, onProgress);
    if (
      !extracted ||
      mountGen !== this.mountGeneration ||
      extractGen !== this.extractGeneration ||
      this.pdfDoc !== doc ||
      this.currentBook?.id !== bookId
    ) {
      return;
    }

    this.sentenceRects = extracted.rects;
    this.extractedSentences = extracted.sentences;
    this.pageSentences = extracted.pageSentences;
    await this.onSentencesExtracted(
      bookId,
      extracted.sentences,
      extracted.toc,
      extracted.newCursor,
      preservingPos,
    );
    if (
      mountGen !== this.mountGeneration ||
      extractGen !== this.extractGeneration ||
      this.pdfDoc !== doc ||
      this.currentBook?.id !== bookId
    ) {
      return;
    }
    if (this.reflowActive) {
      this.buildReflowDom();
      this.syncHighlight(extracted.newCursor);
    } else {
      this.refreshVisibleHitLayers(extracted.newCursor);
    }
  }

  private async extractSentencesData(
    preservingPos: boolean,
    mountGen: number,
    extractGen: number,
    collectDimensions: boolean,
    onProgress?: (msg: string) => void,
  ): Promise<{
    sentences: SentenceItem[];
    rects: RectNorm[][];
    pageSentences: Map<number, number[]>;
    toc: TocEntry[];
    newCursor: number;
    baseDimensions: Array<{ width: number; height: number }>;
  } | null> {
    const doc = this.pdfDoc;
    const book = this.currentBook;
    if (!doc || !book) return null;
    const isStale = () =>
      mountGen !== this.mountGeneration ||
      extractGen !== this.extractGeneration ||
      this.pdfDoc !== doc;

    const oldSid = state.tts.sentence_idx;
    const oldPage = state.sentences[oldSid]?.page ?? 1;
    const oldSnippet = state.sentences[oldSid]?.text.slice(0, 48) ?? "";

    const hdrPct = book.pdf_header_ignore_pct;
    const ftrPct = book.pdf_footer_ignore_pct;
    const allLines: PdfLine[] = [];
    const baseDimensions: Array<{ width: number; height: number }> = [];
    const numPages = doc.numPages;

    for (let p = 1; p <= numPages; p++) {
      if (isStale()) return null;
      if (p === 1 || p % 15 === 0 || p === numPages) {
        onProgress?.(tr("pdf_indexing_page", { current: p, total: numPages }));
      }
      const page = await doc.getPage(p);
      try {
        if (isStale()) return null;
        const vp = page.getViewport({ scale: 1.0 });
        if (collectDimensions) {
          baseDimensions.push({ width: vp.width, height: vp.height });
        }
        const content = await page.getTextContent();
        if (isStale()) return null;
        const spans: PdfSpan[] = [];

        for (const rawItem of content.items) {
          if (!("str" in rawItem) || !rawItem.str || !rawItem.str.trim()) continue;
          const tx = pdfjsLib.Util.transform(vp.transform, rawItem.transform);
          const fontH = Math.max(8, Math.hypot(rawItem.transform[2], rawItem.transform[3]) || rawItem.height || 12);
          const h = Math.max(0.008, fontH / vp.height);
          const y = tx[5] / vp.height - h * 0.82;
          const x = tx[4] / vp.width;
          const w = Math.max(0.004, rawItem.width / vp.width);
          const centerY = y + h * 0.5;

          if (centerY < hdrPct || centerY > 1.0 - ftrPct) {
            continue;
          }
          spans.push({ page: p, text: rawItem.str, x, y, w, h });
        }

        const pageLines = groupSpansIntoLines(spans);
        allLines.push(...pageLines);
      } finally {
        if (!this.renderedPages.has(p) && !this.renderingPages.has(p)) {
          try {
            page.cleanup();
          } catch {
            // Ignore cleanup errors on already-destroyed pages
          }
        }
      }
    }

    const { sentences, rects } = buildStitchedPdfSentences(allLines);
    const pageSentences = new Map<number, number[]>();
    for (let sid = 0; sid < rects.length; sid++) {
      const seen = new Set<number>();
      for (const r of rects[sid]) {
        if (!seen.has(r.page)) {
          seen.add(r.page);
          let arr = pageSentences.get(r.page);
          if (!arr) {
            arr = [];
            pageSentences.set(r.page, arr);
          }
          arr.push(sid);
        }
      }
    }

    // Extract PDF outline / TOC if present
    const toc = await this.extractOutlineToc(sentences, doc, mountGen);
    if (isStale()) return null;

    let newCursor = book.current_sentence_idx;
    if (preservingPos) {
      newCursor = findPreservedPdfCursor(sentences, oldPage, oldSnippet, oldSid);
    } else {
      newCursor = Math.min(newCursor, Math.max(0, sentences.length - 1));
    }

    return { sentences, rects, pageSentences, toc, newCursor, baseDimensions };
  }

  private async extractOutlineToc(
    sentences: SentenceItem[],
    doc: pdfjsLib.PDFDocumentProxy,
    mountGen: number,
  ): Promise<TocEntry[]> {
    if (this.pdfDoc !== doc || mountGen !== this.mountGeneration) return [];
    try {
      const outline = await doc.getOutline();
      if (!outline || outline.length === 0 || this.pdfDoc !== doc || mountGen !== this.mountGeneration) {
        return [];
      }
      const toc: TocEntry[] = [];

      const walk = async (items: typeof outline, level: number) => {
        for (const item of items) {
          if (this.pdfDoc !== doc || mountGen !== this.mountGeneration) return;
          let pageNum = 1;
          try {
            const dest =
              typeof item.dest === "string"
                ? await doc.getDestination(item.dest)
                : item.dest;
            if (this.pdfDoc !== doc || mountGen !== this.mountGeneration) return;
            if (Array.isArray(dest) && dest[0]) {
              const idx = await doc.getPageIndex(dest[0] as never);
              pageNum = idx + 1;
            }
          } catch {
            // Keep fallback pageNum = 1
          }
          const sid = sentences.findIndex((s) => (s.page ?? 1) >= pageNum);
          toc.push({
            title: item.title || tr("pdf_page_sep", { page: pageNum }),
            sentence_idx: Math.max(0, sid),
            page: pageNum,
            level,
          });
          if (item.items?.length) {
            await walk(item.items, level + 1);
          }
        }
      };

      await walk(outline, 1);
      return toc;
    } catch {
      return [];
    }
  }

  private refreshVisibleHitLayers(activeIdx: number): void {
    if (this.reflowActive) return;
    this.pageWraps.forEach((card, pageNum) => {
      if (this.renderedPages.has(pageNum)) {
        this.renderPageHighlights(pageNum);
      } else {
        this.pageRectEls.delete(pageNum);
        const layer = card.querySelector<HTMLElement>(".pdf-highlight-layer");
        if (layer) layer.innerHTML = "";
      }
    });
    if (this.sentenceRects[activeIdx]) {
      for (const r of this.sentenceRects[activeIdx]) {
        this.renderPageHighlights(r.page);
      }
    }
    if (state.searchFocusedSid !== null && this.sentenceRects[state.searchFocusedSid]) {
      for (const r of this.sentenceRects[state.searchFocusedSid]) {
        this.renderPageHighlights(r.page);
      }
    }
  }

  private renderPageHighlights(pageNum: number): void {
    const card = this.pageWraps.get(pageNum);
    if (!card) return;
    const layer = card.querySelector<HTMLElement>(".pdf-highlight-layer");
    if (!layer) return;

    layer.innerHTML = "";
    const pageSids = this.pageSentences.get(pageNum);
    if (!pageSids || pageSids.length === 0) {
      this.pageRectEls.delete(pageNum);
      return;
    }

    const entries: Array<{ sid: number; el: HTMLElement; isFirst: boolean }> = [];
    const frag = document.createDocumentFragment();
    for (const sid of pageSids) {
      const rects = this.sentenceRects[sid];
      const pageRects = rects.filter((r) => r.page === pageNum);
      if (pageRects.length === 0) continue;

      for (let i = 0; i < pageRects.length; i++) {
        const r = pageRects[i];
        const div = document.createElement("div");
        div.dataset.sid = String(sid);
        div.style.left = `${(r.x * 100).toFixed(3)}%`;
        div.style.top = `${(r.y * 100).toFixed(3)}%`;
        div.style.width = `${(r.w * 100).toFixed(3)}%`;
        div.style.height = `${(r.h * 100).toFixed(3)}%`;
        frag.appendChild(div);
        entries.push({ sid, el: div, isFirst: i === 0 });
      }
    }
    layer.appendChild(frag);
    this.pageRectEls.set(pageNum, entries);
    this.updatePageHighlightClasses(pageNum, new Set(state.searchHits));
  }

  private updatePageHighlightClasses(pageNum: number, hitSet: Set<number>): void {
    const entries = this.pageRectEls.get(pageNum);
    if (!entries) {
      this.renderPageHighlights(pageNum);
      return;
    }

    for (const entry of entries) {
      const isActive = entry.sid === this.activeSid;
      const isSearchFocus = entry.sid === state.searchFocusedSid;
      const isSearch = hitSet.has(entry.sid);
      const nextClass = isActive
        ? "pdf-sent-rect active"
        : isSearchFocus
          ? "pdf-sent-rect search-focus"
          : isSearch
            ? "pdf-sent-rect search-hit"
            : "pdf-sent-rect passive";
      if (entry.el.className !== nextClass) {
        entry.el.className = nextClass;
      }
      if (isActive && entry.isFirst) {
        if (!entry.el.hasAttribute("data-active-sid")) {
          entry.el.setAttribute("data-active-sid", "true");
        }
      } else if (entry.el.hasAttribute("data-active-sid")) {
        entry.el.removeAttribute("data-active-sid");
      }
      if (isSearchFocus && entry.isFirst) {
        if (!entry.el.hasAttribute("data-search-focus")) {
          entry.el.setAttribute("data-search-focus", "true");
        }
      } else if (entry.el.hasAttribute("data-search-focus")) {
        entry.el.removeAttribute("data-search-focus");
      }
    }
  }

  public syncHighlight(sentenceIdx: number): void {
    if (!this.currentBook) return;
    const prevSid = this.activeSid;
    const prevSearch = this.prevSearchFocusedSid;
    this.activeSid = sentenceIdx;
    this.prevSearchFocusedSid = state.searchFocusedSid;

    if (this.reflowActive) {
      if (prevSid >= 0 && prevSid !== sentenceIdx) {
        const prev = this.reflowSentElements.get(prevSid);
        if (prev) {
          prev.classList.remove("active");
          prev.removeAttribute("data-active-sid");
        }
      }
      const cur = this.reflowSentElements.get(sentenceIdx);
      if (cur) {
        cur.classList.add("active");
        cur.setAttribute("data-active-sid", "true");
      }
      this.reflowHighlightedSearchEls.forEach((el) => {
        el.classList.remove("search-hit", "search-focus");
        el.removeAttribute("data-search-focus");
      });
      this.reflowHighlightedSearchEls.clear();
      for (const hitSid of state.searchHits) {
        const el = this.reflowSentElements.get(hitSid);
        if (el) {
          el.classList.add("search-hit");
          this.reflowHighlightedSearchEls.add(el);
        }
      }
      if (state.searchFocusedSid !== null) {
        const focusEl = this.reflowSentElements.get(state.searchFocusedSid);
        if (focusEl) {
          focusEl.classList.add("search-focus");
          focusEl.setAttribute("data-search-focus", "true");
          this.reflowHighlightedSearchEls.add(focusEl);
        }
      }
      return;
    }

    const pagesToRefresh = new Set<number>();
    const addPages = (sid: number | null) => {
      if (sid !== null && sid >= 0 && this.sentenceRects[sid]) {
        for (const r of this.sentenceRects[sid]) pagesToRefresh.add(r.page);
      }
    };
    addPages(prevSid);
    addPages(sentenceIdx);
    addPages(prevSearch);
    addPages(state.searchFocusedSid);
    const searchActiveOrCleared =
      state.searchHits.length > 0 ||
      this.hadSearchHighlights ||
      prevSearch !== null ||
      state.searchFocusedSid !== null;
    if (searchActiveOrCleared) {
      for (const pageNum of this.renderedPages) {
        pagesToRefresh.add(pageNum);
      }
    }
    this.hadSearchHighlights =
      state.searchHits.length > 0 || state.searchFocusedSid !== null;
    const hitSet = new Set(state.searchHits);
    for (const p of pagesToRefresh) {
      this.updatePageHighlightClasses(p, hitSet);
    }
    this.pruneOffscreenHighlightLayers();
  }

  public scrollToPage(pageNum: number): void {
    if (this.reflowActive) {
      const sec = this.container.querySelector<HTMLElement>(
        `.pdf-reflow-page-block[data-page="${pageNum}"]`,
      );
      if (sec) {
        sec.scrollIntoView({ behavior: "smooth", block: "start" });
      }
      return;
    }
    const card = this.pageWraps.get(pageNum);
    if (card) {
      card.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }
}

function groupSpansIntoLines(spans: PdfSpan[]): PdfLine[] {
  if (spans.length === 0) return [];
  spans.sort((a, b) => (Math.abs(a.y - b.y) > 0.008 ? a.y - b.y : a.x - b.x));

  const lines: PdfLine[] = [];
  let curGroup: PdfSpan[] = [];
  let curY = spans[0].y;

  const flush = (group: PdfSpan[]) => {
    group.sort((a, b) => a.x - b.x);
    let text = "";
    let prevEnd = -1;
    let minX = 1;
    let maxX = 0;
    let minY = 1;
    let maxY = 0;

    for (const sp of group) {
      if (prevEnd >= 0 && sp.x - prevEnd > sp.h * 0.15 && !text.endsWith(" ")) {
        text += " ";
      }
      text += sp.text;
      prevEnd = sp.x + sp.w;
      minX = Math.min(minX, sp.x);
      maxX = Math.max(maxX, sp.x + sp.w);
      minY = Math.min(minY, sp.y);
      maxY = Math.max(maxY, sp.y + sp.h);
    }
    const trimmed = text.replace(/\s+/g, " ").trim();
    if (!trimmed) return;

    const prevLine = lines[lines.length - 1];
    const h = Math.max(0.01, maxY - minY);
    const gap = prevLine ? minY - (prevLine.y + prevLine.h) : 0;
    const paraBreakBefore = prevLine ? gap > h * 0.95 : false;

    lines.push({
      page: group[0].page,
      text: trimmed,
      x: minX,
      y: minY,
      w: Math.max(0.01, maxX - minX),
      h,
      paraBreakBefore,
    });
  };

  for (const sp of spans) {
    if (Math.abs(sp.y - curY) <= Math.max(0.01, sp.h * 0.55)) {
      curGroup.push(sp);
    } else {
      flush(curGroup);
      curGroup = [sp];
      curY = sp.y;
    }
  }
  if (curGroup.length > 0) flush(curGroup);
  return lines;
}

/**
 * Stitches filtered PDF lines across page breaks into clean sentences,
 * preserving de-hyphenation across wrapped lines/pages and mapping each
 * sentence back to its multi-line PDF bounding rects.
 */
export function buildStitchedPdfSentences(lines: PdfLine[]): {
  sentences: SentenceItem[];
  rects: RectNorm[][];
} {
  const sentences: SentenceItem[] = [];
  const rects: RectNorm[][] = [];
  if (lines.length === 0) return { sentences, rects };

  interface TokenChunk {
    text: string;
    rect: RectNorm;
    paraEnd: boolean;
  }

  // Group lines into logical paragraphs first (stitching across page boundaries when not broken)
  const paragraphs: TokenChunk[][] = [];
  let curPara: TokenChunk[] = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (curPara.length > 0) {
      const prev = curPara[curPara.length - 1];
      const crossedPageAfterSentence =
        line.page !== prev.rect.page &&
        /[.!?]["'”’)\]]*$/.test(prev.text.trim());
      if (line.paraBreakBefore || crossedPageAfterSentence) {
        prev.paraEnd = true;
        paragraphs.push(curPara);
        curPara = [];
      }
    }

    let lineText = line.text;
    // De-hyphenate wrapped word across line or page boundary
    if (curPara.length > 0) {
      const prev = curPara[curPara.length - 1];
      const trimmedNext = lineText.trimStart();
      if (
        /\p{L}[-\u00AD\u2010]\s*$/u.test(prev.text) &&
        /^\p{Ll}/u.test(trimmedNext)
      ) {
        prev.text = prev.text.replace(/[-\u00AD\u2010]\s*$/, "");
        lineText = trimmedNext;
      } else if (!/\s$/.test(prev.text)) {
        prev.text += " ";
      }
    }

    curPara.push({
      text: lineText,
      rect: { page: line.page, x: line.x, y: line.y, w: line.w, h: line.h },
      paraEnd: false,
    });
  }
  if (curPara.length > 0) {
    curPara[curPara.length - 1].paraEnd = true;
    paragraphs.push(curPara);
  }

  // Split each paragraph into sentences while associating approximate line rects
  let paraIdx = 0;
  for (const para of paragraphs) {
    const full = para.map((c) => c.text).join("");
    const charToRect: RectNorm[] = [];
    for (const chunk of para) {
      for (let k = 0; k < chunk.text.length; k++) {
        charToRect.push(chunk.rect);
      }
    }

    const parts = splitParagraphKeepOffsets(full);
    for (let j = 0; j < parts.length; j++) {
      const { text, start, end } = parts[j];
      const sid = sentences.length;
      const isLastInPara = j === parts.length - 1;
      const firstRect = charToRect[Math.min(start, charToRect.length - 1)];

      const uniqueRects: RectNorm[] = [];
      for (let c = start; c < end && c < charToRect.length; c++) {
        const r = charToRect[c];
        const last = uniqueRects[uniqueRects.length - 1];
        if (
          !last ||
          last.page !== r.page ||
          Math.abs(last.y - r.y) > 0.002 ||
          Math.abs(last.x - r.x) > 0.002
        ) {
          uniqueRects.push(r);
        }
      }

      sentences.push({
        id: sid,
        text,
        page: firstRect?.page ?? 1,
        paragraph_idx: paraIdx,
        is_paragraph_end: isLastInPara,
        is_section_break: false,
        chapter_idx: null,
      });
      rects.push(uniqueRects);
    }
    paraIdx++;
  }

  return { sentences, rects };
}

const MAX_PDF_SENTENCE_CHARS = 320;
const PDF_CLOSING_DELIMS = new Set(['"', "'", "”", "’", ")", "]", "}", "»", "」", "』", "】", "》", "）"]);

export function splitParagraphKeepOffsets(
  paragraph: string,
): Array<{ text: string; start: number; end: number }> {
  const out: Array<{ text: string; start: number; end: number }> = [];
  const regex = /[^.!?。！？]+(?:[.!?。！？]+["'”’)\]}»」』】》）]*|$)/g;
  let match: RegExpExecArray | null;
  let bufferStart = -1;
  let bufferText = "";

  const pushTrimmed = (rawStart: number, rawEnd: number, rawText: string) => {
    const trimmed = rawText.trim();
    if (!trimmed) return;
    const leadWs = rawText.length - rawText.trimStart().length;
    const trailWs = rawText.length - rawText.trimEnd().length;
    const trimmedStart = rawStart + leadWs;
    const trimmedEnd = Math.max(trimmedStart, rawEnd - trailWs);
    if (trimmed.length <= MAX_PDF_SENTENCE_CHARS) {
      out.push({ text: trimmed, start: trimmedStart, end: trimmedEnd });
    } else {
      pushOversizedPdfSentence(paragraph, trimmedStart, trimmedEnd, out);
    }
  };

  while ((match = regex.exec(paragraph)) !== null) {
    const raw = match[0];
    if (!raw.trim()) continue;
    const mStart = match.index;
    const mEnd = mStart + raw.length;

    if (bufferStart < 0) bufferStart = mStart;
    bufferText += raw;

    // Protect short abbreviations like "Dr.", "Mr.", "U.S.", "Ph.D.", "Fig.", and inline decimals/dots
    const trimmed = bufferText.trim();
    const endsWithSingleDot = /(?:^|[^.])\.$/.test(raw);
    const nextIsAlphaNum = mEnd < paragraph.length && /^[\p{L}\d]/u.test(paragraph[mEnd]);
    if (
      (endsWithSingleDot && nextIsAlphaNum) ||
      /\b(?:Mr|Mrs|Ms|Dr|Prof|Sr|Jr|St|vs|etc|e\.g|i\.e|U\.S(?:\.A)?|U\.K|Ph\.D|No|Fig|Ch|Vol|pp)\.$/.test(trimmed)
    ) {
      continue;
    }
    pushTrimmed(bufferStart, mEnd, bufferText);
    bufferStart = -1;
    bufferText = "";
  }

  if (bufferText.trim()) {
    pushTrimmed(Math.max(0, bufferStart), paragraph.length, bufferText);
  }
  return out;
}

function pushOversizedPdfSentence(
  paragraph: string,
  start: number,
  end: number,
  out: Array<{ text: string; start: number; end: number }>,
): void {
  const trimBounds = (s: number, e: number): [number, number] | null => {
    let lo = s;
    let hi = e;
    while (lo < hi && /\s/.test(paragraph[lo])) lo++;
    while (hi > lo && /\s/.test(paragraph[hi - 1])) hi--;
    return lo < hi ? [lo, hi] : null;
  };

  const safeMid = (s: number, e: number): number => {
    let m = s + Math.floor((e - s) / 2);
    if (m > s && m < e) {
      const code = paragraph.charCodeAt(m);
      if (code >= 0xdc00 && code <= 0xdfff) {
        m = m > s + 1 ? m - 1 : m + 1;
      }
    }
    return m;
  };

  const skipClosers = (idx: number, hi: number): number => {
    let cur = idx;
    while (cur + 1 < hi && PDF_CLOSING_DELIMS.has(paragraph[cur + 1])) {
      cur++;
    }
    return cur;
  };

  const initial = trimBounds(start, end);
  if (!initial) return;
  const stack: Array<[number, number]> = [initial];

  while (stack.length > 0) {
    const [s, e] = stack.pop()!;
    const trimmed = trimBounds(s, e);
    if (!trimmed) continue;
    const [lo, hi] = trimmed;
    const len = hi - lo;
    if (len <= MAX_PDF_SENTENCE_CHARS) {
      out.push({ text: paragraph.slice(lo, hi), start: lo, end: hi });
      continue;
    }

    const mid = safeMid(lo, hi);
    const minSide = Math.max(1, Math.min(mid - lo, Math.floor(len / 4)));
    const minSplit = lo + minSide;
    const maxSplit = hi - minSide;

    let bestStrong: { dist: number; idx: number } | null = null;
    let bestComma: { dist: number; idx: number } | null = null;
    let bestWs: { dist: number; idx: number } | null = null;

    const consider = (
      slot: { dist: number; idx: number } | null,
      cand: number,
    ): { dist: number; idx: number } | null => {
      if (cand >= minSplit && cand <= maxSplit && cand > lo && cand < hi) {
        const dist = Math.abs(cand - mid);
        if (!slot || dist < slot.dist) {
          return { dist, idx: cand };
        }
      }
      return slot;
    };

    for (let i = lo; i < hi; i++) {
      const ch = paragraph[i];
      if (ch === ";" || ch === ":") {
        const endClose = skipClosers(i, hi);
        if (endClose + 1 < hi && /\s/.test(paragraph[endClose + 1])) {
          bestStrong = consider(bestStrong, endClose + 1);
        }
      } else if (ch === "—" || ch === "–" || ch === "…") {
        let endMark = i;
        while (endMark + 1 < hi && "—–…".includes(paragraph[endMark + 1])) {
          endMark++;
        }
        const endClose = skipClosers(endMark, hi);
        bestStrong = consider(bestStrong, endClose + 1);
      } else if (ch === "；" || ch === "：") {
        const endClose = skipClosers(i, hi);
        bestStrong = consider(bestStrong, endClose + 1);
      } else if (ch === ",") {
        const endClose = skipClosers(i, hi);
        if (endClose + 1 < hi && /\s/.test(paragraph[endClose + 1])) {
          bestComma = consider(bestComma, endClose + 1);
        }
      } else if (ch === "，" || ch === "、") {
        const endClose = skipClosers(i, hi);
        bestComma = consider(bestComma, endClose + 1);
      } else if (/\s/.test(ch)) {
        bestWs = consider(bestWs, i);
      }
    }

    const chosen = bestStrong?.idx ?? bestComma?.idx ?? bestWs?.idx ?? mid;
    let leftBounds = trimBounds(lo, chosen);
    let rightBounds = trimBounds(chosen, hi);

    if (
      !leftBounds ||
      !rightBounds ||
      leftBounds[1] - leftBounds[0] >= len ||
      rightBounds[1] - rightBounds[0] >= len
    ) {
      leftBounds = trimBounds(lo, mid) ?? [lo, mid];
      rightBounds = trimBounds(mid, hi) ?? [mid, hi];
    }

    stack.push(rightBounds);
    stack.push(leftBounds);
  }
}

function findPreservedPdfCursor(
  sentences: SentenceItem[],
  oldPage: number,
  oldSnippet: string,
  oldSid: number,
): number {
  if (sentences.length === 0) return 0;

  if (oldSnippet) {
    // Prefer an exact match on the current page, then adjacent pages, before falling back
    const onSamePage = sentences.findIndex(
      (s) => (s.page ?? 1) === oldPage && s.text.includes(oldSnippet),
    );
    if (onSamePage >= 0) return onSamePage;

    const nearPage = sentences.findIndex(
      (s) => Math.abs((s.page ?? 1) - oldPage) <= 1 && s.text.includes(oldSnippet),
    );
    if (nearPage >= 0) return nearPage;
  }

  const pageStart = sentences.findIndex((s) => (s.page ?? 1) >= oldPage);
  if (pageStart >= 0) return pageStart;
  return Math.min(oldSid, sentences.length - 1);
}
