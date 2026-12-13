import { tr } from "../i18n";
import { invoke, openDialog } from "../tauri_bridge";
import { Icons } from "../icons";
import { isAndroidPlatform, persistSettings, state } from "../state";
import type {
  BookMeta,
  DeleteFolderResponse,
  LibraryFolder,
  LibrarySortBy,
  LibraryViewMode,
} from "../types";
import { generateAndSavePdfCover } from "./pdf_viewer";
import { escapeAttr, escapeHtml } from "./sidebar";

export interface LibraryHandlers {
  onOpenBook: (bookId: string) => Promise<void>;
  onClose: () => void;
  onLibraryChanged: () => void;
  onActiveBookDeleted?: () => void;
  onToast?: (msg: string) => void;
}

type LibraryTab = "folders" | "all";

type InlinePanelState =
  | null
  | { kind: "create_folder"; error?: string }
  | { kind: "rename_folder"; folderId: string; error?: string }
  | { kind: "delete_folder"; folderId: string };

type OverlayPanelState =
  | null
  | { kind: "move_books"; bookIds: string[]; error?: string }
  | { kind: "book_menu"; bookId: string }
  | { kind: "folder_menu"; folderId: string };

let librarySearchQuery = "";
let activeTab: LibraryTab = "folders";
let activeFolderId: string | null = null;
let inlinePanel: InlinePanelState = null;
let overlayPanel: OverlayPanelState = null;

const selectedBookIds = new Set<string>();
const coverBackfillAttempted = new Set<string>();
let lastSelectedBookId: string | null = null;
let focusedBookId: string | null = null;
let deletingBooks = false;
let confirmingClearAll = false;
let folderOpBusy = false;
let coverBackfillGen = 0;
let coverBackfillRunning = false;

let lastContainer: HTMLElement | null = null;
let lastHandlers: LibraryHandlers | null = null;
let libraryKeydownHandler: ((e: KeyboardEvent) => void) | null = null;

export function cleanupLibraryModal(): void {
  if (libraryKeydownHandler) {
    window.removeEventListener("keydown", libraryKeydownHandler);
    libraryKeydownHandler = null;
  }
  lastContainer = null;
  lastHandlers = null;
  confirmingClearAll = false;
  inlinePanel = null;
  overlayPanel = null;
  folderOpBusy = false;
  coverBackfillGen++;
  coverBackfillRunning = false;
}

export function resetCoverBackfillCache(): void {
  coverBackfillAttempted.clear();
}

export function hasLibrarySelection(): boolean {
  return !isAndroidPlatform() && selectedBookIds.size > 0;
}

export function clearLibrarySelection(): void {
  if (selectedBookIds.size === 0 && lastSelectedBookId === null) return;
  selectedBookIds.clear();
  lastSelectedBookId = null;
  if (state.activeModal === "library" && lastContainer && lastHandlers) {
    renderLibraryContents(lastContainer, lastHandlers);
  }
}

export function hasLibrarySubdialog(): boolean {
  return inlinePanel !== null || overlayPanel !== null || confirmingClearAll;
}

export function closeLibrarySubdialog(): void {
  if (!hasLibrarySubdialog()) return;
  inlinePanel = null;
  overlayPanel = null;
  confirmingClearAll = false;
  if (state.activeModal === "library" && lastContainer && lastHandlers) {
    renderLibraryContents(lastContainer, lastHandlers);
  }
}

export function resetLibrarySearch(): void {
  librarySearchQuery = "";
  activeTab = "folders";
  activeFolderId = null;
  inlinePanel = null;
  overlayPanel = null;
  selectedBookIds.clear();
  lastSelectedBookId = null;
  focusedBookId = null;
  deletingBooks = false;
  confirmingClearAll = false;
  folderOpBusy = false;
}

export function getActiveLibraryFolderTarget(): { id: string; name: string } | null {
  if (
    state.activeModal !== "library" ||
    activeTab !== "folders" ||
    !activeFolderId ||
    librarySearchQuery.trim().length > 0
  ) {
    return null;
  }
  const folder = state.folders.find((f) => f.id === activeFolderId);
  return folder ? { id: folder.id, name: folder.name } : null;
}

export function refreshLibraryModalIfOpen(): void {
  if (state.activeModal === "library" && lastContainer && lastHandlers) {
    renderLibraryContents(lastContainer, lastHandlers);
  }
}

export function sortLibraryByRecent(books: BookMeta[]): BookMeta[] {
  return [...books].sort((a, b) => {
    const aOpened = a.last_opened_at || 0;
    const bOpened = b.last_opened_at || 0;
    if (bOpened !== aOpened) return bOpened - aOpened;
    if (aOpened === 0 && bOpened === 0) {
      return (b.added_at || 0) - (a.added_at || 0);
    }
    return 0;
  });
}

export function sortLibraryBooks(books: BookMeta[], sortBy: LibrarySortBy): BookMeta[] {
  if (sortBy === "title") {
    return [...books].sort((a, b) =>
      a.title.localeCompare(b.title, undefined, { sensitivity: "base", numeric: true }) ||
      (b.added_at || 0) - (a.added_at || 0),
    );
  }
  if (sortBy === "date_added") {
    return [...books].sort(
      (a, b) =>
        (b.added_at || 0) - (a.added_at || 0) ||
        a.title.localeCompare(b.title, undefined, { sensitivity: "base", numeric: true }),
    );
  }
  return sortLibraryByRecent(books);
}

export function sortFoldersAlpha(folders: LibraryFolder[]): LibraryFolder[] {
  return [...folders].sort(
    (a, b) =>
      a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true }) ||
      (a.created_at || 0) - (b.created_at || 0),
  );
}

export function filterLibraryBooks(books: BookMeta[], query: string): BookMeta[] {
  const q = query.trim().toLowerCase();
  if (!q) return books;
  const tokens = q.split(/\s+/).filter(Boolean);
  return books.filter((b) => {
    const title = b.title.toLowerCase();
    const filename = b.original_filename.toLowerCase();
    const format = b.format.toLowerCase();
    return tokens.every(
      (tok) => title.includes(tok) || filename.includes(tok) || format.includes(tok),
    );
  });
}

export function filterLibraryFolders(folders: LibraryFolder[], query: string): LibraryFolder[] {
  const q = query.trim().toLowerCase();
  if (!q) return folders;
  const tokens = q.split(/\s+/).filter(Boolean);
  return folders.filter((f) => {
    const name = f.name.toLowerCase();
    return tokens.every((tok) => name.includes(tok));
  });
}

export function getBookCoverUrl(book: BookMeta, mediaBaseUrl?: string): string | null {
  if (!book.cover_filename) return null;
  const base = (
    mediaBaseUrl ??
    state.bootstrap?.media_base_url ??
    "http://bookmedia.localhost"
  ).replace(/\/+$/, "");
  return `${base}/cover/${encodeURIComponent(book.id)}/${encodeURIComponent(book.cover_filename)}`;
}

function getCoverToneIndex(seed: string): number {
  let hash = 0;
  for (let i = 0; i < seed.length; i++) {
    hash = (hash * 31 + seed.charCodeAt(i)) | 0;
  }
  return Math.abs(hash) % 6;
}

function getViewMode(): LibraryViewMode {
  return state.settings.library_view_mode === "list" ? "list" : "gallery";
}

function getSortBy(): LibrarySortBy {
  const s = state.settings.library_sort_by;
  if (s === "title" || s === "date_added") return s;
  return "recent";
}

function getFolderMap(): Map<string, LibraryFolder> {
  return new Map(state.folders.map((f) => [f.id, f]));
}

function pickBookViaInput(): Promise<File | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept =
      ".pdf,.epub,.docx,.txt,application/pdf,application/epub+zip,application/vnd.openxmlformats-officedocument.wordprocessingml.document,text/plain";
    input.style.display = "none";
    document.body.appendChild(input);
    const cleanup = () => input.remove();
    input.addEventListener("change", () => {
      const file = input.files?.[0] ?? null;
      cleanup();
      resolve(file);
    });
    input.addEventListener("cancel", () => {
      cleanup();
      resolve(null);
    });
    input.click();
  });
}

export async function pickAndImportBook(
  onStatus?: (msg: string) => void,
  folderId?: string | null,
): Promise<BookMeta | null> {
  let picked: string | string[] | null = null;
  const targetFolderId = folderId && folderId.trim().length > 0 ? folderId.trim() : null;
  try {
    picked = await openDialog({
      multiple: false,
      filters: [{ name: tr("library_books_filter"), extensions: ["pdf", "epub", "docx", "txt"] }],
    });
  } catch {
    const file = await pickBookViaInput();
    if (!file) return null;
    onStatus?.(tr("library_importing"));
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    return invoke<BookMeta>("import_book_bytes", {
      filename: file.name,
      bytes,
      folderId: targetFolderId,
    });
  }
  if (!picked || typeof picked !== "string") return null;
  onStatus?.(tr("library_importing"));
  return invoke<BookMeta>("import_book_file", {
    path: picked,
    folderId: targetFolderId,
  });
}

function getVisibleBooks(): BookMeta[] {
  const sortBy = getSortBy();
  const ordered = sortLibraryBooks(state.library, sortBy);
  const trimmed = librarySearchQuery.trim();
  if (trimmed.length > 0) {
    return filterLibraryBooks(ordered, trimmed);
  }
  if (activeTab === "all") {
    return ordered;
  }
  if (activeFolderId !== null) {
    return ordered.filter((b) => b.folder_id === activeFolderId);
  }
  return ordered.filter((b) => !b.folder_id);
}

function getVisibleFolders(): LibraryFolder[] {
  const sorted = sortFoldersAlpha(state.folders);
  const trimmed = librarySearchQuery.trim();
  if (trimmed.length > 0) {
    return filterLibraryFolders(sorted, trimmed);
  }
  if (activeTab === "folders" && activeFolderId === null) {
    return sorted;
  }
  return [];
}

function selectBookRange(
  visibleIds: string[],
  anchorId: string | null,
  targetId: string,
  additive: boolean,
): void {
  const targetIdx = visibleIds.indexOf(targetId);
  if (targetIdx < 0) return;
  const anchorIdx = anchorId ? visibleIds.indexOf(anchorId) : 0;
  const startIdx = anchorIdx >= 0 ? anchorIdx : 0;
  const lo = Math.min(startIdx, targetIdx);
  const hi = Math.max(startIdx, targetIdx);
  if (!additive) {
    selectedBookIds.clear();
  }
  for (let i = lo; i <= hi; i++) {
    selectedBookIds.add(visibleIds[i]);
  }
}

function handleDeletedBooksState(deletedIds: string[], handlers: LibraryHandlers): void {
  const deletedSet = new Set(deletedIds);
  for (const id of deletedIds) {
    selectedBookIds.delete(id);
    coverBackfillAttempted.delete(id);
  }
  if (lastSelectedBookId && deletedSet.has(lastSelectedBookId)) {
    lastSelectedBookId = null;
  }
  if (focusedBookId && deletedSet.has(focusedBookId)) {
    focusedBookId = null;
  }
  if (state.settings.last_book_id && deletedSet.has(state.settings.last_book_id)) {
    state.settings = { ...state.settings, last_book_id: null };
  }
  if (state.activeBook && deletedSet.has(state.activeBook.id)) {
    state.activeBook = null;
    state.sentences = [];
    state.toc = [];
    state.htmlChapters = [];
    handlers.onActiveBookDeleted?.();
  }
}

async function performDeleteBook(
  container: HTMLElement,
  handlers: LibraryHandlers,
  bookId: string,
): Promise<void> {
  if (deletingBooks) return;
  deletingBooks = true;
  if (state.activeModal === "library") {
    renderLibraryContents(container, handlers);
  }
  try {
    state.library = await invoke<BookMeta[]>("delete_book", { bookId });
    handleDeletedBooksState([bookId], handlers);
    handlers.onLibraryChanged();
  } catch (err) {
    handlers.onToast?.(tr("library_delete_failed", { error: String(err) }));
  } finally {
    deletingBooks = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

async function performBatchDelete(
  container: HTMLElement,
  handlers: LibraryHandlers,
  ids: string[],
): Promise<void> {
  if (deletingBooks || ids.length === 0) return;
  deletingBooks = true;
  if (state.activeModal === "library") {
    renderLibraryContents(container, handlers);
  }
  try {
    state.library = await invoke<BookMeta[]>("delete_books", { bookIds: ids });
    handleDeletedBooksState(ids, handlers);
    handlers.onLibraryChanged();
    const noun = ids.length === 1 ? tr("common_book_singular") : tr("common_book_plural");
    handlers.onToast?.(tr("library_deleted_count", { count: ids.length, noun }));
  } catch (err) {
    handlers.onToast?.(tr("library_delete_failed", { error: String(err) }));
  } finally {
    deletingBooks = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

async function performClearAll(
  container: HTMLElement,
  handlers: LibraryHandlers,
): Promise<void> {
  if (deletingBooks) return;
  const allIds = state.library.map((b) => b.id);
  deletingBooks = true;
  if (state.activeModal === "library") {
    renderLibraryContents(container, handlers);
  }
  try {
    state.library = await invoke<BookMeta[]>("clear_library");
    confirmingClearAll = false;
    selectedBookIds.clear();
    lastSelectedBookId = null;
    focusedBookId = null;
    handleDeletedBooksState(allIds, handlers);
    handlers.onLibraryChanged();
    handlers.onToast?.(tr("library_cleared_toast"));
  } catch (err) {
    handlers.onToast?.(tr("library_clear_failed", { error: String(err) }));
  } finally {
    deletingBooks = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

async function performCreateFolder(
  container: HTMLElement,
  handlers: LibraryHandlers,
  rawName: string,
): Promise<void> {
  if (folderOpBusy) return;
  folderOpBusy = true;
  try {
    const created = await invoke<LibraryFolder>("create_folder", { name: rawName });
    state.folders = sortFoldersAlpha([
      ...state.folders.filter((f) => f.id !== created.id),
      created,
    ]);
    activeTab = "folders";
    activeFolderId = null;
    inlinePanel = null;
    handlers.onLibraryChanged();
    handlers.onToast?.(tr("library_folder_created_toast", { name: created.name }));
  } catch (err) {
    inlinePanel = { kind: "create_folder", error: String(err) };
  } finally {
    folderOpBusy = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

async function performRenameFolder(
  container: HTMLElement,
  handlers: LibraryHandlers,
  folderId: string,
  rawName: string,
): Promise<void> {
  if (folderOpBusy) return;
  folderOpBusy = true;
  try {
    state.folders = await invoke<LibraryFolder[]>("rename_folder", {
      folderId,
      name: rawName,
    });
    inlinePanel = null;
    handlers.onLibraryChanged();
    const renamed = state.folders.find((f) => f.id === folderId);
    if (renamed) {
      handlers.onToast?.(tr("library_folder_renamed_toast", { name: renamed.name }));
    }
  } catch (err) {
    inlinePanel = { kind: "rename_folder", folderId, error: String(err) };
  } finally {
    folderOpBusy = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

async function performDeleteFolder(
  container: HTMLElement,
  handlers: LibraryHandlers,
  folderId: string,
  deleteBooks: boolean,
): Promise<void> {
  if (folderOpBusy) return;
  const folderName = state.folders.find((f) => f.id === folderId)?.name ?? "";
  const removedBookIds = deleteBooks
    ? state.library.filter((b) => b.folder_id === folderId).map((b) => b.id)
    : [];
  folderOpBusy = true;
  if (state.activeModal === "library") {
    renderLibraryContents(container, handlers);
  }
  try {
    const res = await invoke<DeleteFolderResponse>("delete_folder", {
      folderId,
      deleteBooks,
    });
    state.folders = res.folders;
    state.library = res.library;
    if (activeFolderId === folderId) {
      activeFolderId = null;
    }
    inlinePanel = null;
    overlayPanel = null;
    if (deleteBooks && removedBookIds.length > 0) {
      handleDeletedBooksState(removedBookIds, handlers);
    }
    handlers.onLibraryChanged();
    handlers.onToast?.(tr("library_folder_deleted_toast", { name: folderName }));
  } catch (err) {
    handlers.onToast?.(tr("library_delete_failed", { error: String(err) }));
  } finally {
    folderOpBusy = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

function requestDeleteFolder(
  container: HTMLElement,
  handlers: LibraryHandlers,
  folderId: string,
): void {
  const count = state.library.filter((b) => b.folder_id === folderId).length;
  overlayPanel = null;
  if (count === 0) {
    void performDeleteFolder(container, handlers, folderId, false);
    return;
  }
  inlinePanel = { kind: "delete_folder", folderId };
  renderLibraryContents(container, handlers);
}

async function performMoveBooks(
  container: HTMLElement,
  handlers: LibraryHandlers,
  bookIds: string[],
  folderId: string | null,
): Promise<void> {
  if (folderOpBusy || bookIds.length === 0) return;
  folderOpBusy = true;
  try {
    state.library = await invoke<BookMeta[]>("move_books_to_folder", {
      bookIds,
      folderId,
    });
    overlayPanel = null;
    selectedBookIds.clear();
    lastSelectedBookId = null;
    handlers.onLibraryChanged();
    const noun = bookIds.length === 1 ? tr("common_book_singular") : tr("common_book_plural");
    handlers.onToast?.(tr("library_moved_toast", { count: bookIds.length, noun }));
  } catch (err) {
    if (overlayPanel?.kind === "move_books") {
      overlayPanel = { ...overlayPanel, error: String(err) };
    } else {
      handlers.onToast?.(String(err));
    }
  } finally {
    folderOpBusy = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

async function performCreateAndMove(
  container: HTMLElement,
  handlers: LibraryHandlers,
  bookIds: string[],
  rawName: string,
): Promise<void> {
  if (folderOpBusy || bookIds.length === 0) return;
  folderOpBusy = true;
  try {
    const created = await invoke<LibraryFolder>("create_folder", { name: rawName });
    state.folders = sortFoldersAlpha([
      ...state.folders.filter((f) => f.id !== created.id),
      created,
    ]);
    state.library = await invoke<BookMeta[]>("move_books_to_folder", {
      bookIds,
      folderId: created.id,
    });
    overlayPanel = null;
    selectedBookIds.clear();
    lastSelectedBookId = null;
    handlers.onLibraryChanged();
    const noun = bookIds.length === 1 ? tr("common_book_singular") : tr("common_book_plural");
    handlers.onToast?.(tr("library_moved_toast", { count: bookIds.length, noun }));
  } catch (err) {
    if (overlayPanel?.kind === "move_books") {
      overlayPanel = { ...overlayPanel, error: String(err) };
    } else {
      handlers.onToast?.(String(err));
    }
  } finally {
    folderOpBusy = false;
    if (state.activeModal === "library") {
      renderLibraryContents(container, handlers);
    }
  }
}

function applyBookCoverToDom(container: HTMLElement, book: BookMeta): void {
  const coverUrl = getBookCoverUrl(book);
  if (!coverUrl) return;
  const listHost = container.querySelector<HTMLElement>("#library-list-host");
  if (!listHost) return;

  listHost
    .querySelectorAll<HTMLElement>(".book-cover-visual[data-cover-book-id]")
    .forEach((visual) => {
      if (visual.dataset.coverBookId !== book.id) return;
      if (visual.querySelector("img.book-cover-img")) return;
      const img = document.createElement("img");
      img.className = "book-cover-img";
      img.loading = "lazy";
      img.decoding = "async";
      img.alt = "";
      img.draggable = false;
      img.src = coverUrl;
      img.addEventListener("error", () => {
        img.remove();
      });
      visual.appendChild(img);
    });
}

function collectBackfillCandidates(): BookMeta[] {
  const ordered: BookMeta[] = [];
  const seen = new Set<string>();

  const pushIfCandidate = (book: BookMeta) => {
    if (
      seen.has(book.id) ||
      book.cover_filename ||
      coverBackfillAttempted.has(book.id) ||
      (book.format !== "epub" && book.format !== "pdf")
    ) {
      return;
    }
    seen.add(book.id);
    ordered.push(book);
  };

  for (const b of getVisibleBooks()) {
    pushIfCandidate(b);
  }
  const sortBy = getSortBy();
  const visibleFolders = getVisibleFolders();
  if (visibleFolders.length > 0) {
    const visibleFolderIds = new Set(visibleFolders.map((f) => f.id));
    for (const b of sortLibraryBooks(state.library, sortBy)) {
      if (b.folder_id && visibleFolderIds.has(b.folder_id)) {
        pushIfCandidate(b);
      }
    }
  }
  for (const b of sortLibraryBooks(state.library, sortBy)) {
    pushIfCandidate(b);
  }
  return ordered;
}

function scheduleMissingCoverBackfill(container: HTMLElement): void {
  if (coverBackfillRunning || state.activeModal !== "library") return;
  const candidates = collectBackfillCandidates();
  if (candidates.length === 0) return;

  const gen = coverBackfillGen;
  coverBackfillRunning = true;

  void (async () => {
    try {
      const epubs = candidates.filter((b) => b.format === "epub");
      const pdfs = candidates.filter((b) => b.format === "pdf");

      for (let i = 0; i < epubs.length; i += 6) {
        if (gen !== coverBackfillGen || state.activeModal !== "library") return;
        const chunk = epubs.slice(i, i + 6).map((b) => b.id);
        for (const id of chunk) coverBackfillAttempted.add(id);

        let updatedList: BookMeta[] = [];
        try {
          const res = await invoke<BookMeta[]>("ensure_epub_covers", { bookIds: chunk });
          if (Array.isArray(res)) updatedList = res;
        } catch {
          // Non-fatal: placeholder cover remains intact
        }

        if (gen !== coverBackfillGen || state.activeModal !== "library") return;
        if (updatedList.length > 0) {
          const updatedMap = new Map(updatedList.map((b) => [b.id, b]));
          state.library = state.library.map((item) => updatedMap.get(item.id) ?? item);
          if (state.activeBook) {
            const activeUpd = updatedMap.get(state.activeBook.id);
            if (activeUpd) {
              state.activeBook = { ...state.activeBook, cover_filename: activeUpd.cover_filename };
            }
          }
          for (const updated of updatedList) {
            applyBookCoverToDom(container, updated);
          }
        }
      }

      for (const pdfCandidate of pdfs) {
        if (gen !== coverBackfillGen || state.activeModal !== "library") return;
        const latest = state.library.find((b) => b.id === pdfCandidate.id);
        if (!latest || latest.cover_filename) continue;
        coverBackfillAttempted.add(latest.id);
        const updated = await generateAndSavePdfCover(
          { ...latest },
          () => gen !== coverBackfillGen || state.activeModal !== "library",
        );
        if (gen !== coverBackfillGen || state.activeModal !== "library") return;
        if (updated) {
          applyBookCoverToDom(container, updated);
        }
      }
    } finally {
      if (gen === coverBackfillGen) {
        coverBackfillRunning = false;
        if (state.activeModal === "library" && collectBackfillCandidates().length > 0) {
          scheduleMissingCoverBackfill(container);
        }
      }
    }
  })();
}

function renderBookCoverVisual(
  book: BookMeta,
  variant: "card" | "thumb" | "stack",
): string {
  const tone = getCoverToneIndex(book.id || book.title);
  const coverUrl = getBookCoverUrl(book);
  const showTitleInFallback = variant !== "stack";
  const imgHtml = coverUrl
    ? `<img class="book-cover-img" src="${escapeAttr(coverUrl)}" alt="" loading="lazy" decoding="async" draggable="false" />`
    : "";

  return `
    <div class="book-cover-visual book-cover-${variant} cover-tone-${tone}" data-cover-book-id="${escapeAttr(book.id)}">
      <div class="book-cover-fallback">
        <span class="book-cover-spine" aria-hidden="true"></span>
        ${
          showTitleInFallback
            ? `<span class="book-cover-fallback-title">${escapeHtml(book.title)}</span>`
            : ""
        }
        <span class="book-cover-fallback-fmt">${escapeHtml(book.format.toUpperCase())}</span>
      </div>
      ${imgHtml}
    </div>
  `;
}

function renderFolderCard(folder: LibraryFolder, folderBooks: BookMeta[]): string {
  const count = folderBooks.length;
  const noun = count === 1 ? tr("common_book_singular") : tr("common_book_plural");
  const countText = tr("library_folder_book_count", { count, noun });
  const previewBooks = folderBooks.slice(0, 3);

  const stageHtml =
    previewBooks.length > 0
      ? `
        <div class="folder-cover-stack stack-count-${previewBooks.length}" aria-hidden="true">
          ${previewBooks
            .map(
              (b, idx) => `
            <div class="folder-stack-layer layer-${idx}">
              ${renderBookCoverVisual(b, "stack")}
            </div>
          `,
            )
            .join("")}
        </div>
        <div class="folder-shelf-ledge" aria-hidden="true"></div>
      `
      : `
        <div class="folder-empty-stage" aria-hidden="true">
          ${Icons.folder(34)}
        </div>
      `;

  return `
    <div
      class="folder-card"
      data-folder-id="${escapeAttr(folder.id)}"
      role="button"
      tabindex="0"
      aria-label="${escapeAttr(`${folder.name} (${countText})`)}"
    >
      <div class="folder-card-stage">
        ${stageHtml}
        <span class="folder-card-badge">${escapeHtml(String(count))}</span>
      </div>
      <div class="folder-card-footer">
        <div class="folder-card-meta">
          <strong class="folder-card-name">${escapeHtml(folder.name)}</strong>
          <span class="folder-card-count">${escapeHtml(countText)}</span>
        </div>
        <button
          type="button"
          class="icon-btn library-card-menu-btn"
          data-folder-menu="${escapeAttr(folder.id)}"
          title="${escapeAttr(tr("library_more_actions"))}"
          aria-label="${escapeAttr(tr("library_more_actions"))}"
        >${Icons.moreVertical(15)}</button>
      </div>
    </div>
  `;
}

function renderFolderRow(folder: LibraryFolder, folderBooks: BookMeta[], isAndroid: boolean): string {
  const count = folderBooks.length;
  const noun = count === 1 ? tr("common_book_singular") : tr("common_book_plural");
  const countText = tr("library_folder_book_count", { count, noun });

  return `
    <div
      class="folder-row"
      data-folder-id="${escapeAttr(folder.id)}"
      role="button"
      tabindex="0"
      aria-label="${escapeAttr(`${folder.name} (${countText})`)}"
    >
      <div class="folder-row-icon" aria-hidden="true">
        ${Icons.folder(20)}
      </div>
      <div class="folder-row-info">
        <strong class="folder-row-name">${escapeHtml(folder.name)}</strong>
        <span class="folder-row-count">${escapeHtml(countText)}</span>
      </div>
      <div class="folder-row-actions">
        ${
          !isAndroid
            ? `
          <button type="button" class="icon-btn" data-rename-folder="${escapeAttr(folder.id)}" title="${escapeAttr(tr("library_folder_rename"))}" aria-label="${escapeAttr(tr("library_folder_rename"))}">${Icons.edit(15)}</button>
          <button type="button" class="icon-btn" data-delete-folder="${escapeAttr(folder.id)}" title="${escapeAttr(tr("library_folder_delete"))}" aria-label="${escapeAttr(tr("library_folder_delete"))}">${Icons.trash()}</button>
        `
            : `
          <button type="button" class="icon-btn" data-folder-menu="${escapeAttr(folder.id)}" title="${escapeAttr(tr("library_more_actions"))}" aria-label="${escapeAttr(tr("library_more_actions"))}">${Icons.moreVertical(16)}</button>
        `
        }
      </div>
    </div>
  `;
}

function renderBookCard(
  b: BookMeta,
  isAndroid: boolean,
  folderName: string | null,
): string {
  const isCurrent = state.activeBook?.id === b.id;
  const isSelected = !isAndroid && selectedBookIds.has(b.id);
  const isFocused = !isAndroid && focusedBookId === b.id;
  const pct =
    b.total_sentences > 0
      ? Math.round(((b.current_sentence_idx + 1) / b.total_sentences) * 100)
      : 0;
  const subLabel = folderName
    ? folderName
    : b.total_sentences > 0
      ? `${pct}%`
      : tr("library_ready_to_read");

  return `
    <div
      class="book-card${isSelected ? " selected" : ""}${isFocused ? " focused" : ""}${isCurrent ? " active-book" : ""}"
      data-book-id="${escapeAttr(b.id)}"
      ${!isAndroid ? 'draggable="true"' : ""}
    >
      <div class="book-card-cover-wrap">
        ${renderBookCoverVisual(b, "card")}
        ${
          !isAndroid
            ? `<input type="checkbox" class="library-book-checkbox book-card-checkbox" data-select-book="${escapeAttr(b.id)}" aria-label="${escapeAttr(tr("library_select_book_aria", { title: b.title }))}" ${isSelected ? "checked" : ""} ${deletingBooks ? "disabled" : ""} />`
            : ""
        }
        ${
          isCurrent
            ? `<span class="book-card-now-badge">${escapeHtml(tr("library_now_reading"))}</span>`
            : `<span class="book-card-fmt-badge">${escapeHtml(b.format.toUpperCase())}</span>`
        }
        ${
          !isAndroid
            ? `<button type="button" class="btn-secondary book-card-open-pill" data-open-book="${escapeAttr(b.id)}">${escapeHtml(isCurrent ? tr("library_resume") : tr("library_open"))}</button>`
            : ""
        }
        <div class="book-card-progress-track" aria-hidden="true">
          <div class="book-card-progress-fill" style="width:${Math.max(0, Math.min(100, pct))}%"></div>
        </div>
      </div>
      <div class="book-card-footer">
        <div class="book-card-meta">
          <strong class="book-card-title" title="${escapeAttr(b.title)}">${escapeHtml(b.title)}</strong>
          <span class="book-card-sub${folderName ? " is-folder" : ""}" title="${escapeAttr(subLabel)}">
            ${folderName ? `${Icons.folder(11)}<span>${escapeHtml(folderName)}</span>` : escapeHtml(subLabel)}
          </span>
        </div>
        <button
          type="button"
          class="icon-btn library-card-menu-btn"
          data-book-menu="${escapeAttr(b.id)}"
          title="${escapeAttr(tr("library_more_actions"))}"
          aria-label="${escapeAttr(tr("library_more_actions"))}"
        >${Icons.moreVertical(15)}</button>
      </div>
    </div>
  `;
}

function renderBookRow(
  b: BookMeta,
  isAndroid: boolean,
  folderName: string | null,
): string {
  const isCurrent = state.activeBook?.id === b.id;
  const isSelected = !isAndroid && selectedBookIds.has(b.id);
  const isFocused = !isAndroid && focusedBookId === b.id;
  const pct =
    b.total_sentences > 0
      ? Math.round(((b.current_sentence_idx + 1) / b.total_sentences) * 100)
      : 0;

  return `
    <div
      class="book-row${isSelected ? " selected" : ""}${isFocused ? " focused" : ""}"
      data-book-id="${escapeAttr(b.id)}"
      ${!isAndroid ? 'draggable="true"' : ""}
    >
      ${
        !isAndroid
          ? `<input type="checkbox" class="library-book-checkbox" data-select-book="${escapeAttr(b.id)}" aria-label="${escapeAttr(tr("library_select_book_aria", { title: b.title }))}" ${isSelected ? "checked" : ""} ${deletingBooks ? "disabled" : ""} />`
          : ""
      }
      <div class="book-row-thumb">
        ${renderBookCoverVisual(b, "thumb")}
      </div>
      <div class="book-row-main">
        <div class="book-row-title-line">
          <strong class="book-row-title">${escapeHtml(b.title)}</strong>
          <span class="flag-tag">${escapeHtml(b.format.toUpperCase())}</span>
          ${isCurrent ? `<span class="flag-tag">${escapeHtml(tr("library_now_reading"))}</span>` : ""}
        </div>
        <div class="book-row-sub">
          ${
            folderName
              ? `<span class="library-folder-pill">${Icons.folder(11)}<span>${escapeHtml(folderName)}</span></span>`
              : ""
          }
          <span class="book-row-progress">
            ${escapeHtml(
              b.total_sentences > 0
                ? tr("library_progress_read", {
                    pct,
                    current: b.current_sentence_idx + 1,
                    total: b.total_sentences,
                  })
                : tr("library_ready_to_read"),
            )}
          </span>
        </div>
      </div>
      <div class="book-row-actions">
        ${
          !isAndroid
            ? `
          <button type="button" class="icon-btn" data-move-book="${escapeAttr(b.id)}" title="${escapeAttr(tr("library_move_btn"))}" aria-label="${escapeAttr(tr("library_move_btn"))}" ${deletingBooks ? "disabled" : ""}>${Icons.folderMove(16)}</button>
          <button type="button" class="btn-secondary" data-open-book="${escapeAttr(b.id)}">${escapeHtml(isCurrent ? tr("library_resume") : tr("library_open"))}</button>
          <button type="button" class="icon-btn" data-delete-book="${escapeAttr(b.id)}" title="${escapeAttr(tr("library_delete_tooltip"))}" aria-label="${escapeAttr(tr("library_delete_tooltip"))}" ${deletingBooks ? "disabled" : ""}>${Icons.trash()}</button>
        `
            : `
          <button type="button" class="icon-btn" data-book-menu="${escapeAttr(b.id)}" title="${escapeAttr(tr("library_more_actions"))}" aria-label="${escapeAttr(tr("library_more_actions"))}" ${deletingBooks ? "disabled" : ""}>${Icons.moreVertical(16)}</button>
        `
        }
      </div>
    </div>
  `;
}

function renderBreadcrumb(container: HTMLElement, handlers: LibraryHandlers): void {
  const host = container.querySelector<HTMLElement>("#library-breadcrumb-host");
  if (!host) return;

  const trimmed = librarySearchQuery.trim();
  const folder =
    activeTab === "folders" && activeFolderId && !trimmed
      ? state.folders.find((f) => f.id === activeFolderId) ?? null
      : null;

  if (!folder) {
    host.innerHTML = "";
    host.classList.add("hidden");
    return;
  }

  host.classList.remove("hidden");
  const folderBookCount = state.library.filter((b) => b.folder_id === folder.id).length;

  host.innerHTML = `
    <div class="library-breadcrumb-bar">
      <div class="library-breadcrumb-trail">
        <button type="button" class="library-crumb-root" id="btn-library-crumb-root" title="${escapeAttr(tr("library_root_label"))}">
          ${Icons.home(14)}
          <span>${escapeHtml(tr("library_root_label"))}</span>
        </button>
        <span class="library-crumb-sep" aria-hidden="true">${Icons.chevronRight(14)}</span>
        <span class="library-crumb-current">${escapeHtml(folder.name)}</span>
        <span class="library-crumb-count">(${folderBookCount})</span>
      </div>
      <div class="library-breadcrumb-actions">
        <button type="button" class="icon-btn" id="btn-crumb-rename-folder" title="${escapeAttr(tr("library_folder_rename"))}" aria-label="${escapeAttr(tr("library_folder_rename"))}">${Icons.edit(15)}</button>
        <button type="button" class="icon-btn" id="btn-crumb-delete-folder" title="${escapeAttr(tr("library_folder_delete"))}" aria-label="${escapeAttr(tr("library_folder_delete"))}">${Icons.trash()}</button>
      </div>
    </div>
  `;

  const rootBtn = host.querySelector<HTMLButtonElement>("#btn-library-crumb-root");
  rootBtn?.addEventListener("click", () => {
    activeFolderId = null;
    selectedBookIds.clear();
    lastSelectedBookId = null;
    focusedBookId = null;
    renderLibraryContents(container, handlers);
  });

  if (!isAndroidPlatform() && rootBtn) {
    rootBtn.addEventListener("dragover", (e) => {
      if (e.dataTransfer?.types.includes("application/x-bookreader-books")) {
        e.preventDefault();
        rootBtn.classList.add("drop-target");
      }
    });
    rootBtn.addEventListener("dragleave", () => {
      rootBtn.classList.remove("drop-target");
    });
    rootBtn.addEventListener("drop", (e) => {
      e.preventDefault();
      rootBtn.classList.remove("drop-target");
      const raw = e.dataTransfer?.getData("application/x-bookreader-books");
      if (!raw) return;
      try {
        const ids = JSON.parse(raw) as string[];
        if (Array.isArray(ids) && ids.length > 0) {
          void performMoveBooks(container, handlers, ids, null);
        }
      } catch {
        // ignore invalid drop payload
      }
    });
  }

  host.querySelector("#btn-crumb-rename-folder")?.addEventListener("click", () => {
    inlinePanel = { kind: "rename_folder", folderId: folder.id };
    renderLibraryContents(container, handlers);
  });

  host.querySelector("#btn-crumb-delete-folder")?.addEventListener("click", () => {
    requestDeleteFolder(container, handlers, folder.id);
  });
}

function renderActionHost(
  container: HTMLElement,
  handlers: LibraryHandlers,
  visibleIds: string[],
  isAndroid: boolean,
  modKey: string,
): void {
  const actionBarHost = container.querySelector<HTMLElement>("#library-action-host");
  if (!actionBarHost) return;

  const total = state.library.length;

  if (inlinePanel?.kind === "create_folder") {
    actionBarHost.innerHTML = `
      <form class="library-inline-form" id="library-folder-form">
        <input
          type="text"
          id="library-folder-name-input"
          placeholder="${escapeAttr(tr("library_folder_name_placeholder"))}"
          maxlength="80"
          autocomplete="off"
        />
        <div class="library-inline-form-actions">
          <button type="button" class="btn-secondary" id="btn-folder-form-cancel" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("common_cancel"))}</button>
          <button type="submit" class="btn-primary" id="btn-folder-form-submit" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("library_folder_create"))}</button>
        </div>
        ${inlinePanel.error ? `<div class="error-text library-inline-error">${escapeHtml(inlinePanel.error)}</div>` : ""}
      </form>
    `;
    const input = actionBarHost.querySelector<HTMLInputElement>("#library-folder-name-input");
    input?.focus();
    actionBarHost.querySelector("#btn-folder-form-cancel")?.addEventListener("click", () => {
      inlinePanel = null;
      renderLibraryContents(container, handlers);
    });
    actionBarHost.querySelector("#library-folder-form")?.addEventListener("submit", (e) => {
      e.preventDefault();
      void performCreateFolder(container, handlers, input?.value ?? "");
    });
    return;
  }

  if (inlinePanel?.kind === "rename_folder") {
    const renameFolderId = inlinePanel.folderId;
    const renameError = inlinePanel.error;
    const folder = state.folders.find((f) => f.id === renameFolderId);
    if (!folder) {
      inlinePanel = null;
    } else {
      actionBarHost.innerHTML = `
        <form class="library-inline-form" id="library-folder-form">
          <input
            type="text"
            id="library-folder-name-input"
            value="${escapeAttr(folder.name)}"
            placeholder="${escapeAttr(tr("library_folder_name_placeholder"))}"
            maxlength="80"
            autocomplete="off"
          />
          <div class="library-inline-form-actions">
            <button type="button" class="btn-secondary" id="btn-folder-form-cancel" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("common_cancel"))}</button>
            <button type="submit" class="btn-primary" id="btn-folder-form-submit" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("library_folder_save"))}</button>
          </div>
          ${renameError ? `<div class="error-text library-inline-error">${escapeHtml(renameError)}</div>` : ""}
        </form>
      `;
      const input = actionBarHost.querySelector<HTMLInputElement>("#library-folder-name-input");
      if (input) {
        input.focus();
        input.select();
      }
      actionBarHost.querySelector("#btn-folder-form-cancel")?.addEventListener("click", () => {
        inlinePanel = null;
        renderLibraryContents(container, handlers);
      });
      actionBarHost.querySelector("#library-folder-form")?.addEventListener("submit", (e) => {
        e.preventDefault();
        void performRenameFolder(container, handlers, folder.id, input?.value ?? "");
      });
      return;
    }
  }

  if (inlinePanel?.kind === "delete_folder") {
    const deleteFolderId = inlinePanel.folderId;
    const folder = state.folders.find((f) => f.id === deleteFolderId);
    if (!folder) {
      inlinePanel = null;
    } else {
      const count = state.library.filter((b) => b.folder_id === folder.id).length;
      const noun = count === 1 ? tr("common_book_singular") : tr("common_book_plural");
      actionBarHost.innerHTML = `
        <div class="library-confirm-banner" role="alert">
          <div class="library-confirm-copy">
            <strong>${escapeHtml(tr("library_folder_delete_title", { name: folder.name }))}</strong>
            <span>${escapeHtml(tr("library_folder_delete_desc", { count, noun }))}</span>
          </div>
          <div class="library-confirm-actions">
            <button type="button" class="btn-secondary" id="btn-folder-del-cancel" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("common_cancel"))}</button>
            <button type="button" class="btn-secondary" id="btn-folder-del-keep" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("library_folder_delete_keep"))}</button>
            <button type="button" class="btn-danger" id="btn-folder-del-books" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("library_folder_delete_with_books", { count }))}</button>
          </div>
        </div>
      `;
      actionBarHost.querySelector("#btn-folder-del-cancel")?.addEventListener("click", () => {
        inlinePanel = null;
        renderLibraryContents(container, handlers);
      });
      actionBarHost.querySelector("#btn-folder-del-keep")?.addEventListener("click", () => {
        void performDeleteFolder(container, handlers, folder.id, false);
      });
      actionBarHost.querySelector("#btn-folder-del-books")?.addEventListener("click", () => {
        void performDeleteFolder(container, handlers, folder.id, true);
      });
      return;
    }
  }

  if (total === 0) {
    confirmingClearAll = false;
    actionBarHost.innerHTML = "";
    return;
  }

  if (isAndroid) {
    if (confirmingClearAll) {
      actionBarHost.innerHTML = `
        <div class="library-confirm-banner" role="alert">
          <div class="library-confirm-copy">
            <strong>${escapeHtml(tr("library_clear_all_confirm_title", { count: total }))}</strong>
            <span>${escapeHtml(tr("library_clear_all_confirm_desc"))}</span>
          </div>
          <div class="library-confirm-actions">
            <button type="button" class="btn-secondary" id="btn-library-clear-cancel" ${deletingBooks ? "disabled" : ""}>${escapeHtml(tr("common_cancel"))}</button>
            <button type="button" class="btn-danger" id="btn-library-clear-confirm" ${deletingBooks ? "disabled" : ""}>${escapeHtml(tr("library_clear_all_confirm_action", { count: total }))}</button>
          </div>
        </div>
      `;
      actionBarHost.querySelector("#btn-library-clear-cancel")?.addEventListener("click", () => {
        confirmingClearAll = false;
        renderLibraryContents(container, handlers);
      });
      actionBarHost.querySelector("#btn-library-clear-confirm")?.addEventListener("click", () => {
        void performClearAll(container, handlers);
      });
    } else {
      actionBarHost.innerHTML = "";
    }
    return;
  }

  const selectedCount = selectedBookIds.size;
  const allVisibleSelected =
    visibleIds.length > 0 && visibleIds.every((id) => selectedBookIds.has(id));
  const someVisibleSelected =
    !allVisibleSelected && visibleIds.some((id) => selectedBookIds.has(id));

  actionBarHost.innerHTML = `
    <div class="library-selection-bar">
      <div class="library-selection-left">
        <label class="checkbox-label">
          <input type="checkbox" id="library-select-all" ${allVisibleSelected ? "checked" : ""} ${visibleIds.length === 0 || deletingBooks ? "disabled" : ""} />
          <span>${escapeHtml(tr("library_select_all"))}</span>
        </label>
        <span class="library-selection-meta">
          ${escapeHtml(
            selectedCount > 0
              ? tr("library_selected_count", { count: selectedCount })
              : tr("library_multiselect_hint", { mod: modKey }),
          )}
        </span>
      </div>
      ${
        selectedCount > 0
          ? `
        <div class="library-selection-actions">
          <button type="button" class="btn-secondary" id="btn-library-move-sel" ${deletingBooks || folderOpBusy ? "disabled" : ""}>
            ${Icons.folderMove(15)}
            <span>${escapeHtml(tr("library_move_selected", { count: selectedCount }))}</span>
          </button>
          <button type="button" class="btn-secondary" id="btn-library-clear-sel" ${deletingBooks ? "disabled" : ""}>${escapeHtml(tr("library_clear_selection"))}</button>
          <button type="button" class="btn-danger" id="btn-library-delete-sel" ${deletingBooks ? "disabled" : ""}>
            ${Icons.trash()}
            <span>${escapeHtml(tr("library_delete_selected", { count: selectedCount }))}</span>
          </button>
        </div>
      `
          : ""
      }
    </div>
  `;

  const selectAllEl = actionBarHost.querySelector<HTMLInputElement>("#library-select-all");
  if (selectAllEl) {
    selectAllEl.indeterminate = someVisibleSelected;
    selectAllEl.addEventListener("change", () => {
      if (selectAllEl.checked) {
        for (const id of visibleIds) selectedBookIds.add(id);
        if (visibleIds.length > 0) {
          lastSelectedBookId = visibleIds[visibleIds.length - 1];
        }
      } else {
        for (const id of visibleIds) selectedBookIds.delete(id);
        lastSelectedBookId = null;
      }
      renderLibraryContents(container, handlers);
    });
  }

  actionBarHost.querySelector("#btn-library-move-sel")?.addEventListener("click", () => {
    overlayPanel = { kind: "move_books", bookIds: Array.from(selectedBookIds) };
    renderLibraryContents(container, handlers);
  });

  actionBarHost.querySelector("#btn-library-clear-sel")?.addEventListener("click", () => {
    selectedBookIds.clear();
    lastSelectedBookId = null;
    renderLibraryContents(container, handlers);
  });

  actionBarHost.querySelector("#btn-library-delete-sel")?.addEventListener("click", () => {
    void performBatchDelete(container, handlers, Array.from(selectedBookIds));
  });
}

function renderOverlayHost(container: HTMLElement, handlers: LibraryHandlers): void {
  const host = container.querySelector<HTMLElement>("#library-overlay-host");
  if (!host) return;

  if (!overlayPanel) {
    host.innerHTML = "";
    host.classList.add("hidden");
    return;
  }

  if (overlayPanel.kind === "move_books") {
    const validIds = overlayPanel.bookIds.filter((id) => state.library.some((b) => b.id === id));
    if (validIds.length === 0) {
      overlayPanel = null;
      host.innerHTML = "";
      host.classList.add("hidden");
      return;
    }
    const singleBook =
      validIds.length === 1 ? state.library.find((b) => b.id === validIds[0]) ?? null : null;
    const currentFolderId = singleBook ? singleBook.folder_id ?? null : undefined;
    const noun = validIds.length === 1 ? tr("common_book_singular") : tr("common_book_plural");
    const sortedFolders = sortFoldersAlpha(state.folders);

    host.classList.remove("hidden");
    host.innerHTML = `
      <div class="library-overlay-backdrop" id="library-overlay-backdrop">
        <div class="library-overlay-sheet" role="dialog" aria-label="${escapeAttr(tr("library_move_to_title"))}">
          <div class="library-overlay-header">
            <div>
              <strong>${escapeHtml(tr("library_move_to_title"))}</strong>
              <div class="library-overlay-sub">${escapeHtml(tr("library_move_to_subtitle", { count: validIds.length, noun }))}</div>
            </div>
            <button type="button" class="icon-btn" id="btn-library-overlay-close" title="${escapeAttr(tr("common_close"))}">${Icons.close(16)}</button>
          </div>
          <div class="library-move-list">
            <button
              type="button"
              class="library-move-option${currentFolderId === null ? " current" : ""}"
              data-move-dest=""
              ${folderOpBusy ? "disabled" : ""}
            >
              ${Icons.home(16)}
              <span>${escapeHtml(tr("library_root_unfiled"))}</span>
              ${currentFolderId === null ? `<span class="library-move-check">${Icons.check()}</span>` : ""}
            </button>
            ${sortedFolders
              .map(
                (f) => `
              <button
                type="button"
                class="library-move-option${currentFolderId === f.id ? " current" : ""}"
                data-move-dest="${escapeAttr(f.id)}"
                ${folderOpBusy ? "disabled" : ""}
              >
                ${Icons.folder(16)}
                <span>${escapeHtml(f.name)}</span>
                ${currentFolderId === f.id ? `<span class="library-move-check">${Icons.check()}</span>` : ""}
              </button>
            `,
              )
              .join("")}
          </div>
          <form class="library-create-move-form" id="library-create-move-form">
            <input
              type="text"
              id="library-create-move-input"
              placeholder="${escapeAttr(tr("library_folder_name_placeholder"))}"
              maxlength="80"
              autocomplete="off"
            />
            <button type="submit" class="btn-primary" id="btn-library-create-move" ${folderOpBusy ? "disabled" : ""}>${escapeHtml(tr("library_create_and_move"))}</button>
          </form>
          ${overlayPanel.error ? `<div class="error-text" style="padding:0 14px 12px;">${escapeHtml(overlayPanel.error)}</div>` : ""}
        </div>
      </div>
    `;

    host.querySelector("#library-overlay-backdrop")?.addEventListener("click", (e) => {
      if (e.target === e.currentTarget) {
        overlayPanel = null;
        renderOverlayHost(container, handlers);
      }
    });
    host.querySelector("#btn-library-overlay-close")?.addEventListener("click", () => {
      overlayPanel = null;
      renderOverlayHost(container, handlers);
    });
    host.querySelectorAll<HTMLButtonElement>("[data-move-dest]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const dest = btn.dataset.moveDest || null;
        void performMoveBooks(container, handlers, validIds, dest);
      });
    });
    host.querySelector("#library-create-move-form")?.addEventListener("submit", (e) => {
      e.preventDefault();
      const input = host.querySelector<HTMLInputElement>("#library-create-move-input");
      void performCreateAndMove(container, handlers, validIds, input?.value ?? "");
    });
    return;
  }

  if (overlayPanel.kind === "book_menu") {
    const menuBookId = overlayPanel.bookId;
    const book = state.library.find((b) => b.id === menuBookId);
    if (!book) {
      overlayPanel = null;
      host.innerHTML = "";
      host.classList.add("hidden");
      return;
    }
    const isCurrent = state.activeBook?.id === book.id;

    host.classList.remove("hidden");
    host.innerHTML = `
      <div class="library-overlay-backdrop" id="library-overlay-backdrop">
        <div class="library-overlay-sheet" role="dialog" aria-label="${escapeAttr(book.title)}">
          <div class="library-overlay-header">
            <strong class="library-overlay-title-clamp">${escapeHtml(book.title)}</strong>
            <button type="button" class="icon-btn" id="btn-library-overlay-close" title="${escapeAttr(tr("common_close"))}">${Icons.close(16)}</button>
          </div>
          <div class="library-action-menu-list">
            <button type="button" class="library-action-menu-btn" data-overlay-open-book="${escapeAttr(book.id)}">
              ${Icons.play(15)}
              <span>${escapeHtml(isCurrent ? tr("library_resume") : tr("library_open"))}</span>
            </button>
            <button type="button" class="library-action-menu-btn" data-overlay-move-book="${escapeAttr(book.id)}">
              ${Icons.folderMove(16)}
              <span>${escapeHtml(tr("library_move_to_title"))}</span>
            </button>
            <button type="button" class="library-action-menu-btn danger" data-overlay-delete-book="${escapeAttr(book.id)}" ${deletingBooks ? "disabled" : ""}>
              ${Icons.trash()}
              <span>${escapeHtml(tr("library_delete_tooltip"))}</span>
            </button>
          </div>
        </div>
      </div>
    `;

    host.querySelector("#library-overlay-backdrop")?.addEventListener("click", (e) => {
      if (e.target === e.currentTarget) {
        overlayPanel = null;
        renderOverlayHost(container, handlers);
      }
    });
    host.querySelector("#btn-library-overlay-close")?.addEventListener("click", () => {
      overlayPanel = null;
      renderOverlayHost(container, handlers);
    });
    host.querySelector("[data-overlay-open-book]")?.addEventListener("click", async () => {
      overlayPanel = null;
      handlers.onClose();
      await handlers.onOpenBook(book.id);
    });
    host.querySelector("[data-overlay-move-book]")?.addEventListener("click", () => {
      overlayPanel = { kind: "move_books", bookIds: [book.id] };
      renderOverlayHost(container, handlers);
    });
    host.querySelector("[data-overlay-delete-book]")?.addEventListener("click", () => {
      overlayPanel = null;
      void performDeleteBook(container, handlers, book.id);
    });
    return;
  }

  if (overlayPanel.kind === "folder_menu") {
    const menuFolderId = overlayPanel.folderId;
    const folder = state.folders.find((f) => f.id === menuFolderId);
    if (!folder) {
      overlayPanel = null;
      host.innerHTML = "";
      host.classList.add("hidden");
      return;
    }

    host.classList.remove("hidden");
    host.innerHTML = `
      <div class="library-overlay-backdrop" id="library-overlay-backdrop">
        <div class="library-overlay-sheet" role="dialog" aria-label="${escapeAttr(folder.name)}">
          <div class="library-overlay-header">
            <strong class="library-overlay-title-clamp">${escapeHtml(folder.name)}</strong>
            <button type="button" class="icon-btn" id="btn-library-overlay-close" title="${escapeAttr(tr("common_close"))}">${Icons.close(16)}</button>
          </div>
          <div class="library-action-menu-list">
            <button type="button" class="library-action-menu-btn" data-overlay-open-folder="${escapeAttr(folder.id)}">
              ${Icons.folder(16)}
              <span>${escapeHtml(tr("library_open_folder"))}</span>
            </button>
            <button type="button" class="library-action-menu-btn" data-overlay-rename-folder="${escapeAttr(folder.id)}">
              ${Icons.edit(15)}
              <span>${escapeHtml(tr("library_folder_rename"))}</span>
            </button>
            <button type="button" class="library-action-menu-btn danger" data-overlay-delete-folder="${escapeAttr(folder.id)}">
              ${Icons.trash()}
              <span>${escapeHtml(tr("library_folder_delete"))}</span>
            </button>
          </div>
        </div>
      </div>
    `;

    host.querySelector("#library-overlay-backdrop")?.addEventListener("click", (e) => {
      if (e.target === e.currentTarget) {
        overlayPanel = null;
        renderOverlayHost(container, handlers);
      }
    });
    host.querySelector("#btn-library-overlay-close")?.addEventListener("click", () => {
      overlayPanel = null;
      renderOverlayHost(container, handlers);
    });
    host.querySelector("[data-overlay-open-folder]")?.addEventListener("click", () => {
      overlayPanel = null;
      activeTab = "folders";
      activeFolderId = folder.id;
      selectedBookIds.clear();
      lastSelectedBookId = null;
      renderLibraryContents(container, handlers);
    });
    host.querySelector("[data-overlay-rename-folder]")?.addEventListener("click", () => {
      overlayPanel = null;
      inlinePanel = { kind: "rename_folder", folderId: folder.id };
      renderLibraryContents(container, handlers);
    });
    host.querySelector("[data-overlay-delete-folder]")?.addEventListener("click", () => {
      requestDeleteFolder(container, handlers, folder.id);
    });
  }
}

function syncHeaderControls(container: HTMLElement): void {
  const viewMode = getViewMode();
  const sortBy = getSortBy();

  container.querySelectorAll<HTMLButtonElement>("[data-library-tab]").forEach((btn) => {
    const isActive = btn.dataset.libraryTab === activeTab;
    btn.classList.toggle("active", isActive);
    btn.setAttribute("aria-selected", isActive ? "true" : "false");
  });

  const galleryBtn = container.querySelector<HTMLButtonElement>("#btn-view-gallery");
  const listBtn = container.querySelector<HTMLButtonElement>("#btn-view-list");
  if (galleryBtn) {
    galleryBtn.classList.toggle("active", viewMode === "gallery");
    galleryBtn.setAttribute("aria-pressed", viewMode === "gallery" ? "true" : "false");
  }
  if (listBtn) {
    listBtn.classList.toggle("active", viewMode === "list");
    listBtn.setAttribute("aria-pressed", viewMode === "list" ? "true" : "false");
  }

  const sortSelect = container.querySelector<HTMLSelectElement>("#library-sort-select");
  if (sortSelect && sortSelect.value !== sortBy) {
    sortSelect.value = sortBy;
  }
}

function renderLibraryContents(container: HTMLElement, handlers: LibraryHandlers): void {
  const listHost = container.querySelector<HTMLElement>("#library-list-host");
  const countLabel = container.querySelector<HTMLElement>("#library-count-label");
  const clearBtn = container.querySelector<HTMLButtonElement>("#btn-library-search-clear");
  if (!listHost) return;

  const isAndroid = isAndroidPlatform();
  const isMac =
    state.bootstrap?.platform === "macos" || /Mac/i.test(navigator.platform);
  const modKey = isMac ? "⌘" : "Ctrl";
  const viewMode = getViewMode();
  const sortBy = getSortBy();

  if (activeFolderId && !state.folders.some((f) => f.id === activeFolderId)) {
    activeFolderId = null;
  }

  const existingIds = new Set(state.library.map((b) => b.id));
  for (const id of Array.from(selectedBookIds)) {
    if (!existingIds.has(id)) selectedBookIds.delete(id);
  }
  if (lastSelectedBookId && !existingIds.has(lastSelectedBookId)) {
    lastSelectedBookId = null;
  }
  if (focusedBookId && !existingIds.has(focusedBookId)) {
    focusedBookId = null;
  }

  syncHeaderControls(container);

  const total = state.library.length;
  const trimmedQuery = librarySearchQuery.trim();
  const visibleFolders = getVisibleFolders();
  const visibleBooks = getVisibleBooks();
  const visibleIds = visibleBooks.map((b) => b.id);
  const folderMap = getFolderMap();

  if (countLabel) {
    const noun = total === 1 ? tr("common_book_singular") : tr("common_book_plural");
    countLabel.textContent = trimmedQuery
      ? tr("library_count_filtered", { filtered: visibleBooks.length, total, noun })
      : tr("library_count_total", { total, noun });
  }
  if (clearBtn) {
    clearBtn.classList.toggle("hidden", librarySearchQuery.length === 0);
  }

  renderBreadcrumb(container, handlers);
  renderActionHost(container, handlers, visibleIds, isAndroid, modKey);
  renderOverlayHost(container, handlers);

  const booksByFolder = new Map<string, BookMeta[]>();
  for (const b of sortLibraryBooks(state.library, sortBy)) {
    if (b.folder_id) {
      const list = booksByFolder.get(b.folder_id);
      if (list) list.push(b);
      else booksByFolder.set(b.folder_id, [b]);
    }
  }

  const renderFolderItems = (folders: LibraryFolder[]): string => {
    if (folders.length === 0) return "";
    if (viewMode === "gallery") {
      return `
        <div class="library-gallery-grid">
          ${folders.map((f) => renderFolderCard(f, booksByFolder.get(f.id) ?? [])).join("")}
        </div>
      `;
    }
    return `
      <div class="library-list-stack">
        ${folders.map((f) => renderFolderRow(f, booksByFolder.get(f.id) ?? [], isAndroid)).join("")}
      </div>
    `;
  };

  const renderBookItems = (books: BookMeta[], showFolderBadge: boolean): string => {
    if (books.length === 0) return "";
    if (viewMode === "gallery") {
      return `
        <div class="library-gallery-grid">
          ${books
            .map((b) =>
              renderBookCard(
                b,
                isAndroid,
                showFolderBadge && b.folder_id ? folderMap.get(b.folder_id)?.name ?? null : null,
              ),
            )
            .join("")}
        </div>
      `;
    }
    return `
      <div class="library-list-stack">
        ${books
          .map((b) =>
            renderBookRow(
              b,
              isAndroid,
              showFolderBadge && b.folder_id ? folderMap.get(b.folder_id)?.name ?? null : null,
            ),
          )
          .join("")}
      </div>
    `;
  };

  if (total === 0 && state.folders.length === 0) {
    listHost.innerHTML = `
      <div class="library-empty-state">
        ${escapeHtml(tr("library_empty"))}
      </div>
    `;
    return;
  }

  let bodyHtml = "";

  if (trimmedQuery.length > 0) {
    if (visibleFolders.length === 0 && visibleBooks.length === 0) {
      bodyHtml = `
        <div class="library-empty-search">
          <div>${escapeHtml(tr("library_no_match_all", { query: trimmedQuery }))}</div>
          <button type="button" class="btn-secondary" id="btn-library-clear-empty">${escapeHtml(tr("library_clear_search"))}</button>
        </div>
      `;
    } else {
      if (visibleFolders.length > 0) {
        bodyHtml += `
          <div class="library-section">
            <div class="library-section-label">${escapeHtml(tr("library_folders_section"))}</div>
            ${renderFolderItems(visibleFolders)}
          </div>
        `;
      }
      if (visibleBooks.length > 0) {
        bodyHtml += `
          <div class="library-section">
            <div class="library-section-label">${escapeHtml(tr("library_books_section"))}</div>
            ${renderBookItems(visibleBooks, true)}
          </div>
        `;
      }
    }
  } else if (activeTab === "all") {
    if (visibleBooks.length === 0) {
      bodyHtml = `
        <div class="library-empty-state">
          ${escapeHtml(tr("library_empty"))}
        </div>
      `;
    } else {
      bodyHtml = renderBookItems(visibleBooks, true);
    }
  } else if (activeFolderId !== null) {
    if (visibleBooks.length === 0) {
      bodyHtml = `
        <div class="library-empty-state">
          ${escapeHtml(tr("library_folder_empty"))}
        </div>
      `;
    } else {
      bodyHtml = renderBookItems(visibleBooks, false);
    }
  } else {
    if (visibleFolders.length === 0 && visibleBooks.length === 0) {
      bodyHtml = `
        <div class="library-empty-state">
          ${escapeHtml(tr("library_empty"))}
        </div>
      `;
    } else {
      if (visibleFolders.length > 0) {
        bodyHtml += `
          <div class="library-section">
            ${visibleBooks.length > 0 ? `<div class="library-section-label">${escapeHtml(tr("library_folders_section"))}</div>` : ""}
            ${renderFolderItems(visibleFolders)}
          </div>
        `;
      }
      if (visibleBooks.length > 0) {
        bodyHtml += `
          <div class="library-section">
            ${visibleFolders.length > 0 ? `<div class="library-section-label">${escapeHtml(tr("library_unfiled_section"))}</div>` : ""}
            ${renderBookItems(visibleBooks, false)}
          </div>
        `;
      }
    }
  }

  if (isAndroid && total > 0 && !confirmingClearAll) {
    bodyHtml += `
      <div class="library-clear-all-row">
        <button type="button" class="btn-danger-outline" id="btn-library-clear-all" ${deletingBooks ? "disabled" : ""}>
          ${Icons.trash()}
          <span>${escapeHtml(tr("library_clear_all_btn"))}</span>
        </button>
      </div>
    `;
  }

  listHost.innerHTML = bodyHtml;

  // CSP-safe fallback when cached cover image fails to load
  listHost.querySelectorAll<HTMLImageElement>("img.book-cover-img").forEach((img) => {
    img.addEventListener("error", () => {
      img.remove();
    });
  });

  listHost.querySelector("#btn-library-clear-empty")?.addEventListener("click", () => {
    librarySearchQuery = "";
    const input = container.querySelector<HTMLInputElement>("#library-search-input");
    if (input) {
      input.value = "";
      input.focus();
    }
    renderLibraryContents(container, handlers);
  });

  listHost.querySelector("#btn-library-clear-all")?.addEventListener("click", () => {
    confirmingClearAll = true;
    renderLibraryContents(container, handlers);
  });

  // Folder interactions
  listHost.querySelectorAll<HTMLElement>("[data-folder-id]").forEach((el) => {
    const folderId = el.dataset.folderId!;
    const openFolder = () => {
      librarySearchQuery = "";
      const searchInput = container.querySelector<HTMLInputElement>("#library-search-input");
      if (searchInput) searchInput.value = "";
      activeTab = "folders";
      activeFolderId = folderId;
      selectedBookIds.clear();
      lastSelectedBookId = null;
      focusedBookId = null;
      renderLibraryContents(container, handlers);
    };
    el.addEventListener("click", (e) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest("button")) return;
      openFolder();
    });
    el.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        if ((e.target as HTMLElement | null)?.closest("button")) return;
        e.preventDefault();
        openFolder();
      }
    });

    if (!isAndroid) {
      el.addEventListener("dragover", (e) => {
        if (e.dataTransfer?.types.includes("application/x-bookreader-books")) {
          e.preventDefault();
          el.classList.add("drop-target");
        }
      });
      el.addEventListener("dragleave", () => {
        el.classList.remove("drop-target");
      });
      el.addEventListener("drop", (e) => {
        e.preventDefault();
        el.classList.remove("drop-target");
        const raw = e.dataTransfer?.getData("application/x-bookreader-books");
        if (!raw) return;
        try {
          const ids = JSON.parse(raw) as string[];
          if (Array.isArray(ids) && ids.length > 0) {
            void performMoveBooks(container, handlers, ids, folderId);
          }
        } catch {
          // ignore invalid payload
        }
      });
    }
  });

  listHost.querySelectorAll<HTMLButtonElement>("[data-folder-menu]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      overlayPanel = { kind: "folder_menu", folderId: btn.dataset.folderMenu! };
      renderOverlayHost(container, handlers);
    });
  });

  listHost.querySelectorAll<HTMLButtonElement>("[data-rename-folder]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      inlinePanel = { kind: "rename_folder", folderId: btn.dataset.renameFolder! };
      renderLibraryContents(container, handlers);
    });
  });

  listHost.querySelectorAll<HTMLButtonElement>("[data-delete-folder]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      requestDeleteFolder(container, handlers, btn.dataset.deleteFolder!);
    });
  });

  // Book interactions
  if (!isAndroid) {
    listHost.querySelectorAll<HTMLInputElement>("[data-select-book]").forEach((chk) => {
      chk.addEventListener("click", (e) => {
        e.stopPropagation();
        const id = chk.dataset.selectBook!;
        if (e.shiftKey) {
          e.preventDefault();
          selectBookRange(visibleIds, lastSelectedBookId, id, e.ctrlKey || e.metaKey);
          focusedBookId = id;
          renderLibraryContents(container, handlers);
        }
      });
      chk.addEventListener("change", () => {
        const id = chk.dataset.selectBook!;
        if (chk.checked) {
          selectedBookIds.add(id);
        } else {
          selectedBookIds.delete(id);
        }
        lastSelectedBookId = id;
        focusedBookId = id;
        renderLibraryContents(container, handlers);
      });
    });

    listHost.querySelectorAll<HTMLElement>("[data-book-id]").forEach((item) => {
      const id = item.dataset.bookId!;
      item.addEventListener("click", (e) => {
        const target = e.target as HTMLElement | null;
        if (target?.closest("button, input")) return;
        if (e.shiftKey) {
          window.getSelection()?.removeAllRanges();
          selectBookRange(visibleIds, lastSelectedBookId, id, e.ctrlKey || e.metaKey);
          focusedBookId = id;
        } else if (e.ctrlKey || e.metaKey) {
          if (selectedBookIds.has(id)) selectedBookIds.delete(id);
          else selectedBookIds.add(id);
          lastSelectedBookId = id;
          focusedBookId = id;
        } else {
          if (selectedBookIds.size === 1 && selectedBookIds.has(id)) {
            selectedBookIds.clear();
          } else {
            selectedBookIds.clear();
            selectedBookIds.add(id);
          }
          lastSelectedBookId = id;
          focusedBookId = id;
        }
        renderLibraryContents(container, handlers);
      });

      item.addEventListener("dblclick", async (e) => {
        const target = e.target as HTMLElement | null;
        if (target?.closest("button, input")) return;
        handlers.onClose();
        await handlers.onOpenBook(id);
      });

      item.addEventListener("dragstart", (e) => {
        if (!e.dataTransfer) return;
        const dragIds =
          selectedBookIds.has(id) && selectedBookIds.size > 0
            ? Array.from(selectedBookIds)
            : [id];
        e.dataTransfer.setData("application/x-bookreader-books", JSON.stringify(dragIds));
        e.dataTransfer.effectAllowed = "move";
      });
    });
  } else {
    // On Android, tapping a book card or row opens it directly; the ⋮ button opens actions
    listHost.querySelectorAll<HTMLElement>("[data-book-id]").forEach((item) => {
      item.addEventListener("click", async (e) => {
        const target = e.target as HTMLElement | null;
        if (target?.closest("button, input")) return;
        const id = item.dataset.bookId!;
        handlers.onClose();
        await handlers.onOpenBook(id);
      });
    });
  }

  listHost.querySelectorAll<HTMLButtonElement>("[data-open-book]").forEach((btn) => {
    btn.addEventListener("click", async (e) => {
      e.stopPropagation();
      const id = btn.dataset.openBook!;
      handlers.onClose();
      await handlers.onOpenBook(id);
    });
  });

  listHost.querySelectorAll<HTMLButtonElement>("[data-move-book]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      overlayPanel = { kind: "move_books", bookIds: [btn.dataset.moveBook!] };
      renderOverlayHost(container, handlers);
    });
  });

  listHost.querySelectorAll<HTMLButtonElement>("[data-book-menu]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      overlayPanel = { kind: "book_menu", bookId: btn.dataset.bookMenu! };
      renderOverlayHost(container, handlers);
    });
  });

  listHost.querySelectorAll<HTMLButtonElement>("[data-delete-book]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      if (btn.disabled || deletingBooks) return;
      void performDeleteBook(container, handlers, btn.dataset.deleteBook!);
    });
  });

  scheduleMissingCoverBackfill(container);
}

export function renderLibraryModal(container: HTMLElement, handlers: LibraryHandlers): void {
  cleanupLibraryModal();
  lastContainer = container;
  lastHandlers = handlers;
  const isAndroid = isAndroidPlatform();
  const sortBy = getSortBy();
  const viewMode = getViewMode();

  container.innerHTML = `
    <div class="modal-backdrop" id="modal-backdrop">
      <div class="modal-card wide library-modal-card mobile-page" role="dialog" aria-label="${escapeAttr(tr("library_aria_label"))}">
        <div class="modal-header library-modal-header">
          <div class="library-header-left">
            <span class="modal-title">${escapeHtml(tr("library_title"))}</span>
            <span id="library-count-label" class="library-count-label"></span>
          </div>
          <div class="library-header-actions">
            <button
              type="button"
              class="${isAndroid ? "icon-btn" : "btn-secondary"}"
              id="btn-new-folder"
              title="${escapeAttr(tr("library_new_folder"))}"
              aria-label="${escapeAttr(tr("library_new_folder"))}"
            >
              ${Icons.folderPlus(17)}
              ${!isAndroid ? `<span>${escapeHtml(tr("library_new_folder"))}</span>` : ""}
            </button>
            <button type="button" class="btn-primary library-import-btn" id="btn-import-book">
              ${Icons.plus()}
              <span>${escapeHtml(isAndroid ? tr("library_import_short") : tr("library_import_btn"))}</span>
            </button>
            <button type="button" class="icon-btn" id="btn-modal-close" title="${escapeAttr(tr("common_close"))}" aria-label="${escapeAttr(tr("common_close"))}">${Icons.close()}</button>
          </div>
        </div>

        <div class="library-controls-bar">
          <div class="library-tabs" role="tablist" aria-label="${escapeAttr(tr("library_aria_label"))}">
            <button
              type="button"
              class="library-tab-btn${activeTab === "folders" ? " active" : ""}"
              data-library-tab="folders"
              role="tab"
              aria-selected="${activeTab === "folders" ? "true" : "false"}"
            >${escapeHtml(tr("library_tab_folders"))}</button>
            <button
              type="button"
              class="library-tab-btn${activeTab === "all" ? " active" : ""}"
              data-library-tab="all"
              role="tab"
              aria-selected="${activeTab === "all" ? "true" : "false"}"
            >${escapeHtml(tr("library_tab_all"))}</button>
          </div>

          <div class="library-view-controls">
            <select
              id="library-sort-select"
              class="library-sort-select"
              aria-label="${escapeAttr(tr("library_sort_aria"))}"
              title="${escapeAttr(tr("library_sort_aria"))}"
            >
              <option value="recent"${sortBy === "recent" ? " selected" : ""}>${escapeHtml(tr("library_sort_recent"))}</option>
              <option value="title"${sortBy === "title" ? " selected" : ""}>${escapeHtml(tr("library_sort_title"))}</option>
              <option value="date_added"${sortBy === "date_added" ? " selected" : ""}>${escapeHtml(tr("library_sort_added"))}</option>
            </select>

            <div class="library-view-toggle">
              <button
                type="button"
                class="library-view-btn${viewMode === "gallery" ? " active" : ""}"
                id="btn-view-gallery"
                title="${escapeAttr(tr("library_view_gallery"))}"
                aria-label="${escapeAttr(tr("library_view_gallery"))}"
                aria-pressed="${viewMode === "gallery" ? "true" : "false"}"
              >${Icons.grid(15)}</button>
              <button
                type="button"
                class="library-view-btn${viewMode === "list" ? " active" : ""}"
                id="btn-view-list"
                title="${escapeAttr(tr("library_view_list"))}"
                aria-label="${escapeAttr(tr("library_view_list"))}"
                aria-pressed="${viewMode === "list" ? "true" : "false"}"
              >${Icons.list(15)}</button>
            </div>
          </div>
        </div>

        <div class="library-search-bar">
          <div class="library-search-wrap">
            <span class="library-search-icon" aria-hidden="true">${Icons.search()}</span>
            <input
              type="search"
              id="library-search-input"
              placeholder="${escapeAttr(tr("library_search_placeholder"))}"
              value="${escapeAttr(librarySearchQuery)}"
              autocomplete="off"
              spellcheck="false"
              aria-label="${escapeAttr(tr("library_search_aria"))}"
            />
            <button
              type="button"
              class="icon-btn library-search-clear${librarySearchQuery ? "" : " hidden"}"
              id="btn-library-search-clear"
              title="${escapeAttr(tr("library_clear_search_tooltip"))}"
              aria-label="${escapeAttr(tr("library_clear_search_tooltip"))}"
            >${Icons.close(14)}</button>
          </div>
        </div>

        <div id="library-breadcrumb-host" class="hidden"></div>
        <div id="library-action-host"></div>

        <div class="modal-body library-body" id="library-list-host"></div>

        <div id="library-overlay-host" class="hidden"></div>
      </div>
    </div>
  `;

  renderLibraryContents(container, handlers);

  container.querySelectorAll<HTMLButtonElement>("[data-library-tab]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const nextTab = btn.dataset.libraryTab as LibraryTab;
      if (nextTab === activeTab) {
        if (nextTab === "folders" && activeFolderId !== null) {
          activeFolderId = null;
          selectedBookIds.clear();
          lastSelectedBookId = null;
          focusedBookId = null;
          renderLibraryContents(container, handlers);
        }
        return;
      }
      activeTab = nextTab;
      selectedBookIds.clear();
      lastSelectedBookId = null;
      focusedBookId = null;
      renderLibraryContents(container, handlers);
    });
  });

  container.querySelector("#btn-new-folder")?.addEventListener("click", () => {
    overlayPanel = null;
    inlinePanel = { kind: "create_folder" };
    renderLibraryContents(container, handlers);
  });

  container.querySelector("#btn-view-gallery")?.addEventListener("click", () => {
    if (getViewMode() === "gallery") return;
    void persistSettings({ library_view_mode: "gallery" });
    renderLibraryContents(container, handlers);
  });

  container.querySelector("#btn-view-list")?.addEventListener("click", () => {
    if (getViewMode() === "list") return;
    void persistSettings({ library_view_mode: "list" });
    renderLibraryContents(container, handlers);
  });

  const sortSelect = container.querySelector<HTMLSelectElement>("#library-sort-select");
  sortSelect?.addEventListener("change", () => {
    const val = sortSelect.value as LibrarySortBy;
    if (val !== "recent" && val !== "title" && val !== "date_added") return;
    void persistSettings({ library_sort_by: val });
    renderLibraryContents(container, handlers);
  });

  if (!isAndroid) {
    libraryKeydownHandler = (e: KeyboardEvent) => {
      if (state.activeModal !== "library" || isAndroidPlatform()) return;
      const target = e.target as HTMLElement | null;
      const isTextInput =
        target &&
        (target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable ||
          (target.tagName === "INPUT" && (target as HTMLInputElement).type !== "checkbox"));
      if (isTextInput) return;
      if (overlayPanel !== null || inlinePanel !== null) return;

      const visibleBooks = getVisibleBooks();
      const visibleIds = visibleBooks.map((b) => b.id);
      if (visibleIds.length === 0) return;

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a") {
        e.preventDefault();
        for (const id of visibleIds) selectedBookIds.add(id);
        lastSelectedBookId = visibleIds[visibleIds.length - 1];
        renderLibraryContents(container, handlers);
        return;
      }

      if ((e.key === "Delete" || e.key === "Backspace") && selectedBookIds.size > 0) {
        if (target?.tagName === "BUTTON") return;
        e.preventDefault();
        void performBatchDelete(container, handlers, Array.from(selectedBookIds));
        return;
      }

      if (
        e.key === "ArrowDown" ||
        e.key === "ArrowUp" ||
        e.key === "ArrowRight" ||
        e.key === "ArrowLeft"
      ) {
        e.preventDefault();
        const delta = e.key === "ArrowDown" || e.key === "ArrowRight" ? 1 : -1;
        const curIdx = focusedBookId ? visibleIds.indexOf(focusedBookId) : -1;
        const nextIdx =
          curIdx < 0
            ? delta > 0
              ? 0
              : visibleIds.length - 1
            : Math.max(0, Math.min(visibleIds.length - 1, curIdx + delta));
        const nextId = visibleIds[nextIdx];
        if (e.shiftKey) {
          const anchor = lastSelectedBookId ?? (curIdx >= 0 ? visibleIds[curIdx] : nextId);
          if (!lastSelectedBookId) lastSelectedBookId = anchor;
          selectBookRange(visibleIds, anchor, nextId, false);
        }
        focusedBookId = nextId;
        renderLibraryContents(container, handlers);
        Array.from(container.querySelectorAll<HTMLElement>("[data-book-id]"))
          .find((el) => el.dataset.bookId === nextId)
          ?.scrollIntoView({ block: "nearest" });
        return;
      }

      if (e.code === "Space" && focusedBookId && target?.tagName !== "BUTTON" && target?.tagName !== "INPUT") {
        e.preventDefault();
        if (selectedBookIds.has(focusedBookId)) selectedBookIds.delete(focusedBookId);
        else selectedBookIds.add(focusedBookId);
        lastSelectedBookId = focusedBookId;
        renderLibraryContents(container, handlers);
      }
    };
    window.addEventListener("keydown", libraryKeydownHandler);
  }

  const searchInput = container.querySelector<HTMLInputElement>("#library-search-input");
  searchInput?.addEventListener("input", () => {
    librarySearchQuery = searchInput.value;
    renderLibraryContents(container, handlers);
  });
  searchInput?.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && searchInput.value.length > 0) {
      e.preventDefault();
      e.stopPropagation();
      librarySearchQuery = "";
      searchInput.value = "";
      renderLibraryContents(container, handlers);
    } else if (e.key === "Enter") {
      searchInput.blur();
    }
  });

  container.querySelector("#btn-library-search-clear")?.addEventListener("click", () => {
    librarySearchQuery = "";
    if (searchInput) {
      searchInput.value = "";
      searchInput.focus();
    }
    renderLibraryContents(container, handlers);
  });

  container.querySelector("#modal-backdrop")?.addEventListener("click", (e) => {
    if (e.target === e.currentTarget) handlers.onClose();
  });
  container.querySelector("#btn-modal-close")?.addEventListener("click", handlers.onClose);

  const importBtn = container.querySelector<HTMLButtonElement>("#btn-import-book");
  importBtn?.addEventListener("click", async () => {
    if (importBtn.disabled) return;
    importBtn.disabled = true;
    const targetFolder =
      activeTab === "folders" && !librarySearchQuery.trim() ? activeFolderId : null;
    let book: BookMeta | null = null;
    try {
      book = await pickAndImportBook(undefined, targetFolder);
    } catch (err) {
      handlers.onToast?.(tr("toast_import_failed", { error: String(err) }));
      return;
    } finally {
      if (importBtn.isConnected) importBtn.disabled = false;
    }
    if (!book) return;
    state.library = [book, ...state.library.filter((b) => b.id !== book.id)];
    handlers.onLibraryChanged();
    handlers.onClose();
    await handlers.onOpenBook(book.id);
  });
}
