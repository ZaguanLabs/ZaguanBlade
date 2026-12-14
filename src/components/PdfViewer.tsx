import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import * as pdfjsLib from 'pdfjs-dist';
import type { DocumentInitParameters } from 'pdfjs-dist/types/src/display/api';
import pdfjsWorkerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
import { ChevronLeft, ChevronRight, ZoomIn, ZoomOut, Maximize2, FileText } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { formatUnknownBackendError } from '../utils/backendErrors';
import { useDisplaySettings } from '../contexts/DisplaySettingsContext';

// Use the Vite-bundled worker URL. In Tauri's custom protocol (tauri://),
// PDF.js's origin check fails and it wraps the URL in a blob with
// `await import(url)` — which works correctly with Vite's hashed asset URLs.
pdfjsLib.GlobalWorkerOptions.workerSrc = new URL(pdfjsWorkerUrl, import.meta.url).href;

const MIN_PDF_SCALE = 0.5;
const MAX_PDF_SCALE = 3;
const PAGE_OVERSCAN = 2;
const DEFAULT_PAGE_WIDTH = 612;
const DEFAULT_PAGE_HEIGHT = 792;

interface PdfViewerProps {
    filePath: string;
}

interface ActiveRenderEntry {
    task: pdfjsLib.RenderTask;
    settled: Promise<void>;
}

export const PdfViewer: React.FC<PdfViewerProps> = ({ filePath }) => {
    const { t } = useTranslation();
    const tRef = useRef(t);
    tRef.current = t;

    const { editorFontSize } = useDisplaySettings();
    const canvasRefs = useRef<Map<number, HTMLCanvasElement>>(new Map());
    const pageContainerRefs = useRef<Map<number, HTMLDivElement>>(new Map());
    const activeRenderTasksRef = useRef<Map<number, ActiveRenderEntry>>(new Map());
    const renderedScaleByPageRef = useRef<Map<number, number>>(new Map());
    const visiblePagesSetRef = useRef<Set<number>>(new Set());
    const containerRef = useRef<HTMLDivElement>(null);
    const [pdfDoc, setPdfDoc] = useState<pdfjsLib.PDFDocumentProxy | null>(null);
    const [currentPage, setCurrentPage] = useState(1);
    const [numPages, setNumPages] = useState(0);
    const [visiblePages, setVisiblePages] = useState<number[]>([]);
    const [basePageSize, setBasePageSize] = useState<{ width: number; height: number }>({
        width: DEFAULT_PAGE_WIDTH,
        height: DEFAULT_PAGE_HEIGHT,
    });
    const [pageSizes, setPageSizes] = useState<Record<number, { width: number; height: number }>>({});
    const [scale, setScale] = useState(1.5);
    const [loading, setLoading] = useState(true);
    const [error, setError] = useState<string | null>(null);

    const cancelAllActiveRenders = useCallback(async () => {
        const entries = [...activeRenderTasksRef.current.values()];
        activeRenderTasksRef.current.clear();
        for (const entry of entries) {
            try {
                entry.task.cancel();
            } catch {
                // Ignore cancellation errors on completed tasks
            }
        }
        await Promise.allSettled(entries.map((entry) => entry.settled));
    }, []);

    useEffect(() => {
        setScale(Math.max(MIN_PDF_SCALE, Math.min(MAX_PDF_SCALE, 1.5 * (editorFontSize / 14))));
    }, [editorFontSize]);

    useEffect(() => {
        let isCancelled = false;
        let loadingTask: pdfjsLib.PDFDocumentLoadingTask | null = null;

        async function loadPdf() {
            if (!filePath) return;

            setLoading(true);
            setError(null);
            setPdfDoc(null);
            setNumPages(0);
            setCurrentPage(1);
            setVisiblePages([]);
            setPageSizes({});
            visiblePagesSetRef.current.clear();
            renderedScaleByPageRef.current.clear();
            await cancelAllActiveRenders();
            canvasRefs.current.clear();

            try {
                console.debug('[PDF] Loading file:', filePath);
                
                // Read the PDF file via workspace-contained backend command
                const buffer = await invoke<ArrayBuffer>('read_workspace_binary_file', { path: filePath });
                if (isCancelled) return;

                const fileData = new Uint8Array(buffer);
                console.debug('[PDF] File read successfully, size:', fileData.length, 'bytes');
                
                // Load the PDF from the binary data (fileData is already Uint8Array)
                const documentParams: DocumentInitParameters & { isEvalSupported?: boolean } = {
                    data: fileData,
                    useWorkerFetch: false,
                    isEvalSupported: false,
                    useSystemFonts: true,
                };
                loadingTask = pdfjsLib.getDocument(documentParams);
                const pdf = await loadingTask.promise;
                console.debug('[PDF] PDF loaded successfully, pages:', pdf.numPages);

                if (isCancelled) {
                    await pdf.destroy();
                    return;
                }

                // Measure page 1 at scale=1 for consistent placeholder sizing
                let initialSize = { width: DEFAULT_PAGE_WIDTH, height: DEFAULT_PAGE_HEIGHT };
                if (pdf.numPages > 0) {
                    try {
                        const firstPage = await pdf.getPage(1);
                        try {
                            const vp = firstPage.getViewport({ scale: 1 });
                            if (vp.width > 0 && vp.height > 0) {
                                initialSize = { width: vp.width, height: vp.height };
                            }
                        } finally {
                            firstPage.cleanup();
                        }
                    } catch {
                        // Fall back to US Letter defaults
                    }
                }

                if (isCancelled) {
                    await pdf.destroy();
                    return;
                }

                setBasePageSize(initialSize);
                setPdfDoc(pdf);
                setNumPages(pdf.numPages);
                const initialVisible: number[] = [];
                for (let p = 1; p <= Math.min(pdf.numPages, 1 + PAGE_OVERSCAN); p += 1) {
                    initialVisible.push(p);
                }
                setVisiblePages(initialVisible);
                setLoading(false);
            } catch (err) {
                if (isCancelled) return;
                console.error('[PDF] Error loading PDF:', err);
                setError(`${tRef.current('pdf.loadFailed')}: ${formatUnknownBackendError(err)}`);
                setLoading(false);
            }
        }

        void loadPdf();

        return () => {
            isCancelled = true;
            if (loadingTask) {
                void loadingTask.destroy().catch(() => {});
            }
        };
    }, [cancelAllActiveRenders, filePath]);

    useEffect(() => {
        return () => {
            if (pdfDoc) {
                void cancelAllActiveRenders().finally(() => {
                    void pdfDoc.destroy();
                });
            }
        };
    }, [cancelAllActiveRenders, pdfDoc]);

    // Compute active page window = visible pages expanded by PAGE_OVERSCAN on both sides
    const activePageSet = useMemo(() => {
        const set = new Set<number>();
        if (numPages <= 0) return set;

        const seeds = visiblePages.length > 0 ? visiblePages : [currentPage];
        for (const seed of seeds) {
            const start = Math.max(1, seed - PAGE_OVERSCAN);
            const end = Math.min(numPages, seed + PAGE_OVERSCAN);
            for (let p = start; p <= end; p += 1) {
                set.add(p);
            }
        }
        return set;
    }, [currentPage, numPages, visiblePages]);

    const activePagesKey = useMemo(
        () => [...activePageSet].sort((a, b) => a - b).join(','),
        [activePageSet],
    );

    useEffect(() => {
        let isCancelled = false;
        const activeRenderTasks = activeRenderTasksRef.current;

        async function renderActiveWindow() {
            if (!pdfDoc || numPages === 0) return;

            // Cancel and release backing stores for pages outside the active window
            for (let pageNumber = 1; pageNumber <= numPages; pageNumber += 1) {
                if (activePageSet.has(pageNumber)) continue;

                const inFlight = activeRenderTasks.get(pageNumber);
                if (inFlight) {
                    try {
                        inFlight.task.cancel();
                    } catch {
                        // Ignore already-finished tasks
                    }
                    activeRenderTasks.delete(pageNumber);
                }

                if (renderedScaleByPageRef.current.has(pageNumber)) {
                    renderedScaleByPageRef.current.delete(pageNumber);
                    const canvas = canvasRefs.current.get(pageNumber);
                    if (canvas) {
                        canvas.width = 0;
                        canvas.height = 0;
                    }
                }
            }

            const pagesToRender = [...activePageSet].sort((a, b) => a - b);

            try {
                for (const pageNumber of pagesToRender) {
                    if (isCancelled) return;
                    if (renderedScaleByPageRef.current.get(pageNumber) === scale) {
                        continue;
                    }

                    const canvas = canvasRefs.current.get(pageNumber);
                    if (!canvas) continue;

                    // Await cancellation of any previous render targeting this same canvas
                    const previous = activeRenderTasks.get(pageNumber);
                    if (previous) {
                        try {
                            previous.task.cancel();
                        } catch {
                            // Ignore already-finished tasks
                        }
                        await previous.settled;
                        if (isCancelled) return;
                    }

                    const page = await pdfDoc.getPage(pageNumber);
                    if (isCancelled) {
                        page.cleanup();
                        return;
                    }

                    const baseViewport = page.getViewport({ scale: 1 });
                    if (baseViewport.width > 0 && baseViewport.height > 0) {
                        setPageSizes((prev) => {
                            const existing = prev[pageNumber];
                            if (
                                existing
                                && Math.abs(existing.width - baseViewport.width) < 1
                                && Math.abs(existing.height - baseViewport.height) < 1
                            ) {
                                return prev;
                            }
                            return {
                                ...prev,
                                [pageNumber]: { width: baseViewport.width, height: baseViewport.height },
                            };
                        });
                    }

                    const viewport = page.getViewport({ scale });
                    const context = canvas.getContext('2d');
                    if (!context) {
                        page.cleanup();
                        continue;
                    }

                    canvas.height = Math.max(1, Math.floor(viewport.height));
                    canvas.width = Math.max(1, Math.floor(viewport.width));

                    const renderTask = page.render({
                        canvasContext: context,
                        viewport,
                    } as Parameters<typeof page.render>[0]);

                    const settled = renderTask.promise
                        .then(() => {
                            if (!isCancelled) {
                                renderedScaleByPageRef.current.set(pageNumber, scale);
                            }
                        })
                        .catch((err) => {
                            if (err instanceof Error && err.name === 'RenderingCancelledException') {
                                return;
                            }
                            throw err;
                        })
                        .finally(() => {
                            if (activeRenderTasks.get(pageNumber)?.task === renderTask) {
                                activeRenderTasks.delete(pageNumber);
                            }
                            page.cleanup();
                        });

                    activeRenderTasks.set(pageNumber, { task: renderTask, settled });
                    await settled;
                }
            } catch (err) {
                if (isCancelled || (err instanceof Error && err.name === 'RenderingCancelledException')) return;
                console.error('[PDF] Error rendering pages:', err);
                setError(`${tRef.current('pdf.renderFailed')}: ${formatUnknownBackendError(err)}`);
            }
        }

        void renderActiveWindow();

        return () => {
            isCancelled = true;
            for (const entry of activeRenderTasks.values()) {
                try {
                    entry.task.cancel();
                } catch {
                    // Ignore already-finished tasks
                }
            }
        };
    }, [activePageSet, activePagesKey, numPages, pdfDoc, scale]);

    useEffect(() => {
        if (!containerRef.current || numPages === 0) return;

        const visibleSet = visiblePagesSetRef.current;
        visibleSet.clear();

        const observer = new IntersectionObserver(
            entries => {
                let changed = false;
                let bestPage: number | null = null;
                let bestRatio = -1;

                for (const entry of entries) {
                    const pageNumber = Number(entry.target.getAttribute('data-page-number'));
                    if (!Number.isInteger(pageNumber)) continue;

                    if (entry.isIntersecting) {
                        if (!visibleSet.has(pageNumber)) {
                            visibleSet.add(pageNumber);
                            changed = true;
                        }
                        if (entry.intersectionRatio > bestRatio) {
                            bestRatio = entry.intersectionRatio;
                            bestPage = pageNumber;
                        }
                    } else if (visibleSet.has(pageNumber)) {
                        visibleSet.delete(pageNumber);
                        changed = true;
                    }
                }

                if (bestPage !== null) {
                    setCurrentPage(bestPage);
                }

                if (changed) {
                    const nextVisible = [...visibleSet].sort((a, b) => a - b);
                    if (nextVisible.length > 0) {
                        setVisiblePages(nextVisible);
                    }
                }
            },
            {
                root: containerRef.current,
                threshold: [0, 0.25, 0.5, 0.75],
            }
        );

        pageContainerRefs.current.forEach(node => observer.observe(node));

        return () => observer.disconnect();
    }, [numPages]);

    const scrollToPage = (pageNumber: number) => {
        const container = pageContainerRefs.current.get(pageNumber);
        container?.scrollIntoView({ block: 'start', behavior: 'smooth' });
        setCurrentPage(pageNumber);
        setVisiblePages([pageNumber]);
    };

    const goToPrevPage = () => {
        if (currentPage > 1) {
            scrollToPage(currentPage - 1);
        }
    };

    const goToNextPage = () => {
        if (currentPage < numPages) {
            scrollToPage(currentPage + 1);
        }
    };

    const zoomIn = () => {
        setScale(prev => Math.min(prev + 0.25, MAX_PDF_SCALE));
    };

    const zoomOut = () => {
        setScale(prev => Math.max(prev - 0.25, MIN_PDF_SCALE));
    };

    const fitToWidth = () => {
        if (!containerRef.current || !pdfDoc) return;
        const containerWidth = containerRef.current.clientWidth - 40;
        if (containerWidth <= 0) {
            setScale(MIN_PDF_SCALE);
            return;
        }
        const targetDoc = pdfDoc;
        void targetDoc
            .getPage(currentPage)
            .then(page => {
                try {
                    const viewport = page.getViewport({ scale: 1 });
                    if (viewport.width > 0) {
                        const rawScale = containerWidth / viewport.width;
                        const clampedScale = Math.max(MIN_PDF_SCALE, Math.min(MAX_PDF_SCALE, rawScale));
                        if (Number.isFinite(clampedScale)) {
                            setScale(clampedScale);
                        }
                    }
                } finally {
                    page.cleanup();
                }
            })
            .catch(err => {
                console.error('[PDF] Failed to fit PDF to width:', err);
            });
    };

    if (loading) {
        return (
            <div className="h-full flex items-center justify-center bg-(--bg-app)">
                <div role="status" aria-live="polite" className="flex flex-col items-center gap-3">
                    <div aria-hidden="true" className="animate-spin w-8 h-8 border-2 border-(--accent-ai) border-t-transparent rounded-full" />
                    <p className="text-sm text-(--fg-secondary)">{t('pdf.loading')}</p>
                </div>
            </div>
        );
    }

    if (error) {
        return (
            <div className="h-full flex items-center justify-center bg-(--bg-app)">
                <div role="alert" className="flex flex-col items-center gap-3 max-w-md text-center">
                    <FileText className="w-12 h-12 text-(--state-danger) opacity-50" aria-hidden="true" />
                    <p className="text-sm text-(--state-danger)">{t('pdf.loadFailed')}</p>
                    <p className="text-xs text-(--fg-tertiary) font-mono">{error}</p>
                </div>
            </div>
        );
    }

    return (
        <div className="h-full flex flex-col bg-(--bg-app)" data-font-zoom-scope="editor">
            {/* Toolbar */}
            <div className="flex items-center justify-between px-4 py-2 border-b border-(--border-subtle) bg-(--bg-surface)">
                <div className="flex items-center gap-2">
                    <button
                        type="button"
                        onClick={goToPrevPage}
                        disabled={currentPage <= 1}
                        className="p-1.5 rounded-[calc(var(--panel-radius)*0.35)] hover:bg-(--bg-surface-hover) disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                        title={t('pdf.previousPage')}
                        aria-label={t('pdf.previousPage')}
                    >
                        <ChevronLeft className="w-4 h-4 text-(--fg-secondary)" aria-hidden="true" />
                    </button>
                    <span className="text-xs text-(--fg-secondary) font-mono min-w-[80px] text-center">
                        {currentPage} / {numPages}
                    </span>
                    <button
                        type="button"
                        onClick={goToNextPage}
                        disabled={currentPage >= numPages}
                        className="p-1.5 rounded-[calc(var(--panel-radius)*0.35)] hover:bg-(--bg-surface-hover) disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                        title={t('pdf.nextPage')}
                        aria-label={t('pdf.nextPage')}
                    >
                        <ChevronRight className="w-4 h-4 text-(--fg-secondary)" aria-hidden="true" />
                    </button>
                </div>

                <div className="flex items-center gap-2">
                    <button
                        type="button"
                        onClick={zoomOut}
                        className="p-1.5 rounded-[calc(var(--panel-radius)*0.35)] hover:bg-(--bg-surface-hover) transition-colors"
                        title={t('pdf.zoomOut')}
                        aria-label={t('pdf.zoomOut')}
                    >
                        <ZoomOut className="w-4 h-4 text-(--fg-secondary)" aria-hidden="true" />
                    </button>
                    <span className="text-xs text-(--fg-secondary) font-mono min-w-[50px] text-center">
                        {Math.round(scale * 100)}%
                    </span>
                    <button
                        type="button"
                        onClick={zoomIn}
                        className="p-1.5 rounded-[calc(var(--panel-radius)*0.35)] hover:bg-(--bg-surface-hover) transition-colors"
                        title={t('pdf.zoomIn')}
                        aria-label={t('pdf.zoomIn')}
                    >
                        <ZoomIn className="w-4 h-4 text-(--fg-secondary)" aria-hidden="true" />
                    </button>
                    <button
                        type="button"
                        onClick={fitToWidth}
                        className="p-1.5 rounded-[calc(var(--panel-radius)*0.35)] hover:bg-(--bg-surface-hover) transition-colors"
                        title={t('pdf.fitToWidth')}
                        aria-label={t('pdf.fitToWidth')}
                    >
                        <Maximize2 className="w-4 h-4 text-(--fg-secondary)" aria-hidden="true" />
                    </button>
                </div>
            </div>

            {/* PDF Pages */}
            <div 
                ref={containerRef}
                className="flex-1 overflow-auto bg-(--bg-app)"
            >
                <div className="flex flex-col items-center gap-5 p-5">
                    {Array.from({ length: numPages }, (_, index) => {
                        const pageNumber = index + 1;
                        const size = pageSizes[pageNumber] ?? basePageSize;
                        const targetWidth = Math.round(size.width * scale);
                        const targetHeight = Math.round(size.height * scale);
                        const isActive = activePageSet.has(pageNumber);

                        return (
                            <div
                                key={pageNumber}
                                ref={node => {
                                    if (node) {
                                        pageContainerRefs.current.set(pageNumber, node);
                                    } else {
                                        pageContainerRefs.current.delete(pageNumber);
                                    }
                                }}
                                data-page-number={pageNumber}
                                className="flex items-center justify-center bg-(--bg-surface)/40 shadow-(--shadow-xl)"
                                style={{
                                    width: `${targetWidth}px`,
                                    minHeight: `${targetHeight}px`,
                                    maxWidth: '100%',
                                }}
                            >
                                {isActive && (
                                    <canvas
                                        ref={canvas => {
                                            if (canvas) {
                                                canvasRefs.current.set(pageNumber, canvas);
                                            } else {
                                                canvasRefs.current.delete(pageNumber);
                                            }
                                        }}
                                        data-page-number={pageNumber}
                                        role="img"
                                        aria-label={t('pdf.pageCanvas', { page: pageNumber, total: numPages })}
                                        style={{ maxWidth: '100%', height: 'auto', display: 'block' }}
                                    />
                                )}
                            </div>
                        );
                    })}
                </div>
            </div>
        </div>
    );
};
