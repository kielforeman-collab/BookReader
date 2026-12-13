import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  cleanupLibraryModal,
  renderLibraryModal,
  resetCoverBackfillCache,
  resetLibrarySearch,
} from "../src/components/library_modal";
import { RichViewer } from "../src/components/rich_viewer";
import {
  attachModifierWheelZoom,
  attachTwoFingerPinchZoom,
  ScrollController,
} from "../src/components/scroll_controller";
import { state } from "../src/state";
import type { BookMeta, DocumentPayload } from "../src/types";

function makeEpubBook(id = "epub-1"): BookMeta {
  return {
    id,
    title: "Test EPUB",
    format: "epub",
    stored_filename: `${id}.epub`,
    original_filename: `${id}.epub`,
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

describe("EPUB virtualization, scroll performance, and lazy cover loading", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    state.bootstrap = null;
    state.activeModal = null;
    state.activeBook = null;
    state.library = [];
    state.folders = [];
    state.searchHits = [];
    state.searchFocusedSid = null;
    state.autoScrollEnabled = true;
    state.tts = {
      status: "idle",
      book_id: null,
      sentence_idx: 0,
      word_idx: 0,
      playback_ms: 0,
      sentence_duration_ms: 0,
      total_sentences: 0,
      elapsed_est_sec: 0,
      remaining_est_sec: 0,
      error: null,
    };
    resetLibrarySearch();
    resetCoverBackfillCache();
  });

  afterEach(() => {
    cleanupLibraryModal();
    vi.restoreAllMocks();
  });

  it("virtualizes normal chapters as .br-chapter and chunks giant chapters (>60 elements) into .br-chunk while preserving click-to-jump and direct element lookup", () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const onSentenceClick = vi.fn();
    const viewer = new RichViewer(host, onSentenceClick);

    const smallChapterHtml = `<p><span class="br-sent" data-sid="0">Short opening.</span></p><p><span class="br-sent" data-sid="1">Second line.</span></p>`;
    const bigParagraphs: string[] = [];
    for (let i = 0; i < 125; i++) {
      const sid = i + 2;
      bigParagraphs.push(`<p><span class="br-sent" data-sid="${sid}">Sentence ${sid}.</span></p>`);
    }

    const payload: DocumentPayload = {
      book: makeEpubBook(),
      sentences: [],
      toc: [],
      html_chapters: [
        { title: "Chapter 1", html: smallChapterHtml },
        { title: "Chapter 2", html: bigParagraphs.join("\n") },
      ],
    };

    viewer.mountDocument(payload);

    const chapters = host.querySelectorAll("section.br-chapter");
    expect(chapters.length).toBe(2);
    expect(chapters[0].classList.contains("br-chapter-chunked")).toBe(false);
    expect(chapters[0].querySelectorAll(".br-chunk").length).toBe(0);

    expect(chapters[1].classList.contains("br-chapter-chunked")).toBe(true);
    const chunks = chapters[1].querySelectorAll(".br-chunk");
    expect(chunks.length).toBe(3); // 125 paragraphs -> 50 + 50 + 25
    expect(chunks[0].children.length).toBe(50);
    expect(chunks[1].children.length).toBe(50);
    expect(chunks[2].children.length).toBe(25);

    expect(host.querySelectorAll(".br-sent").length).toBe(127);

    state.searchFocusedSid = 110;
    viewer.syncHighlight(75);
    expect(viewer.getActiveElement()?.dataset.sid).toBe("75");
    expect(viewer.getSearchFocusElement()?.dataset.sid).toBe("110");

    viewer.getActiveElement()!.click();
    expect(onSentenceClick).toHaveBeenCalledWith(75);
  });

  it("uses ScrollController direct element resolvers instead of scanning the full viewport DOM", () => {
    const vp = document.createElement("div");
    const backBtn = document.createElement("button");
    const activeEl = document.createElement("span");
    const searchEl = document.createElement("span");
    vp.appendChild(activeEl);
    vp.appendChild(searchEl);
    document.body.appendChild(vp);

    vp.scrollTo = vi.fn();
    vi.spyOn(vp, "getBoundingClientRect").mockReturnValue({
      top: 0,
      bottom: 800,
      left: 0,
      right: 600,
      width: 600,
      height: 800,
      x: 0,
      y: 0,
      toJSON: () => {},
    });
    vi.spyOn(activeEl, "getBoundingClientRect").mockReturnValue({
      top: 500,
      bottom: 520,
      left: 0,
      right: 100,
      width: 100,
      height: 20,
      x: 0,
      y: 500,
      toJSON: () => {},
    });
    vi.spyOn(searchEl, "getBoundingClientRect").mockReturnValue({
      top: 620,
      bottom: 640,
      left: 0,
      right: 100,
      width: 100,
      height: 20,
      x: 0,
      y: 620,
      toJSON: () => {},
    });

    const querySpy = vi.spyOn(vp, "querySelector");
    const getActiveElement = vi.fn(() => activeEl);
    const getSearchFocusElement = vi.fn(() => searchEl);

    const ctrl = new ScrollController(vp, backBtn, {
      getActiveElement,
      getSearchFocusElement,
    });

    ctrl.scrollToActiveElement(true, true);
    ctrl.scrollToSearchFocus();

    expect(getActiveElement).toHaveBeenCalledTimes(1);
    expect(getSearchFocusElement).toHaveBeenCalledTimes(1);
    expect(querySpy).not.toHaveBeenCalled();
    expect(vp.scrollTo).toHaveBeenCalledTimes(2);
  });

  it("attaches Ctrl/Meta wheel zoom listener only while modifier is held and detaches cleanly on keyup and blur", () => {
    const vp = document.createElement("div");
    const addSpy = vi.spyOn(vp, "addEventListener");
    const removeSpy = vi.spyOn(vp, "removeEventListener");
    const onZoomStep = vi.fn();

    const cleanup = attachModifierWheelZoom(vp, () => true, onZoomStep);

    // Zero passive:false wheel listeners at idle
    const initialWheelAdds = addSpy.mock.calls.filter(([type]) => type === "wheel");
    expect(initialWheelAdds.length).toBe(0);

    // Pressing Control attaches one { passive: false } wheel listener (even across key repeats)
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Control", ctrlKey: true }));
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Control", ctrlKey: true, repeat: true }));
    const activeWheelAdds = addSpy.mock.calls.filter(([type]) => type === "wheel");
    expect(activeWheelAdds.length).toBe(1);
    expect(activeWheelAdds[0][2]).toEqual({ passive: false });

    const wheelEvt = new WheelEvent("wheel", { deltaY: -80, ctrlKey: true, cancelable: true });
    vp.dispatchEvent(wheelEvt);
    expect(wheelEvt.defaultPrevented).toBe(true);
    expect(onZoomStep).toHaveBeenCalledWith(0.1);

    // Releasing Control detaches the wheel listener
    window.dispatchEvent(new KeyboardEvent("keyup", { key: "Control", ctrlKey: false }));
    expect(removeSpy.mock.calls.filter(([type]) => type === "wheel").length).toBe(1);

    // Re-attach on Meta and verify window blur also detaches it
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Meta", metaKey: true }));
    expect(addSpy.mock.calls.filter(([type]) => type === "wheel").length).toBe(2);
    window.dispatchEvent(new Event("blur"));
    expect(removeSpy.mock.calls.filter(([type]) => type === "wheel").length).toBe(2);

    cleanup();
  });

  it("attaches { passive: false } touchmove pinch listener only during 2-finger touch and detaches when fingers lift", () => {
    const vp = document.createElement("div");
    const addSpy = vi.spyOn(vp, "addEventListener");
    const removeSpy = vi.spyOn(vp, "removeEventListener");
    const onZoomStep = vi.fn();

    const cleanup = attachTwoFingerPinchZoom(vp, () => true, onZoomStep);

    expect(addSpy.mock.calls.filter(([type]) => type === "touchmove").length).toBe(0);

    // Single-finger touch must NOT attach touchmove
    const oneTouchStart = new Event("touchstart", { cancelable: true }) as TouchEvent;
    Object.defineProperty(oneTouchStart, "touches", {
      value: [{ clientX: 100, clientY: 100 }],
    });
    vp.dispatchEvent(oneTouchStart);
    expect(addSpy.mock.calls.filter(([type]) => type === "touchmove").length).toBe(0);

    // Two-finger pinch attaches { passive: false } touchmove and steps zoom
    const twoTouchStart = new Event("touchstart", { cancelable: true }) as TouchEvent;
    Object.defineProperty(twoTouchStart, "touches", {
      value: [
        { clientX: 100, clientY: 100 },
        { clientX: 200, clientY: 100 },
      ],
    });
    vp.dispatchEvent(twoTouchStart);

    const moveAdds = addSpy.mock.calls.filter(([type]) => type === "touchmove");
    expect(moveAdds.length).toBe(1);
    expect(moveAdds[0][2]).toEqual({ passive: false });

    const twoTouchMove = new Event("touchmove", { cancelable: true }) as TouchEvent;
    Object.defineProperty(twoTouchMove, "touches", {
      value: [
        { clientX: 100, clientY: 100 },
        { clientX: 260, clientY: 100 },
      ],
    });
    vp.dispatchEvent(twoTouchMove);
    expect(twoTouchMove.defaultPrevented).toBe(true);
    expect(onZoomStep).toHaveBeenCalledWith(0.1);

    // Lifting fingers detaches touchmove
    const touchEnd = new Event("touchend", { cancelable: true }) as TouchEvent;
    Object.defineProperty(touchEnd, "touches", { value: [] });
    vp.dispatchEvent(touchEnd);
    expect(removeSpy.mock.calls.filter(([type]) => type === "touchmove").length).toBe(1);

    cleanup();
  });

  it("renders library cover images with loading=lazy and decoding=async", () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    state.activeModal = "library";
    state.library = [makeEpubBook("lib-cover-1")];

    renderLibraryModal(host, {
      onOpenBook: vi.fn(async () => {}),
      onClose: vi.fn(),
      onLibraryChanged: vi.fn(),
    });

    const img = host.querySelector<HTMLImageElement>("img.book-cover-img");
    expect(img).not.toBeNull();
    expect(img?.getAttribute("loading")).toBe("lazy");
    expect(img?.getAttribute("decoding")).toBe("async");
  });
});
