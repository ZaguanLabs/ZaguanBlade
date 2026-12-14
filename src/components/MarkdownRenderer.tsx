import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import remarkGfm from 'remark-gfm';
import remarkBreaks from 'remark-breaks';
import {
    parseMarkdownIntoBlocks,
    Streamdown,
    type Components as StreamdownComponents,
    type ControlsConfig,
    type StreamdownProps,
} from 'streamdown';
import { Copy, Check } from 'lucide-react';
import { createIncrementalMarkdownBlockParser } from '../utils/streamRendering';
import { classifyMarkdownHref, isSafeMarkdownImageSrc } from '../utils/markdownSafety';
import { ConfirmModal } from './ui/Modal';

interface MarkdownRendererProps {
    content: string;
    className?: string;
    profile?: 'default' | 'reasoning';
    mode?: StreamdownProps['mode'];
}

interface MarkdownRenderContextValue {
    isStreaming: boolean;
    disableSyntaxHighlight: boolean;
    onRequestExternalLink?: (url: string) => void;
}

const MarkdownRenderContext = createContext<MarkdownRenderContextValue>({
    isStreaming: false,
    disableSyntaxHighlight: false,
});

function openConfirmedExternalUrl(url: string): void {
    if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
        void invoke('plugin:opener|open_url', { url }).catch(() => {
            window.open(url, '_blank', 'noopener,noreferrer');
        });
        return;
    }
    window.open(url, '_blank', 'noopener,noreferrer');
}

const SafeMarkdownLink: React.FC<{ href?: string; children?: React.ReactNode }> = ({ href, children }) => {
    const { onRequestExternalLink } = useContext(MarkdownRenderContext);
    const classified = classifyMarkdownHref(href);

    if (classified.kind === 'blocked') {
        return <span className="text-(--markdown-body)">{children}</span>;
    }

    if (classified.kind === 'anchor') {
        return (
            <a
                href={classified.url}
                className="text-(--markdown-link) hover:text-(--markdown-link-hover) hover:underline transition-colors"
            >
                {children}
            </a>
        );
    }

    return (
        <a
            href={classified.url}
            target="_blank"
            rel="noopener noreferrer"
            title={classified.url}
            onClick={(event) => {
                event.preventDefault();
                if (onRequestExternalLink) {
                    onRequestExternalLink(classified.url);
                } else {
                    openConfirmedExternalUrl(classified.url);
                }
            }}
            className="text-(--markdown-link) hover:text-(--markdown-link-hover) hover:underline transition-colors"
        >
            {children}
        </a>
    );
};

const SafeMarkdownImage: React.FC<{ src?: string; alt?: string }> = ({ src, alt }) => {
    const { t } = useTranslation();
    if (!isSafeMarkdownImageSrc(src)) {
        return (
            <span
                className="inline-flex items-center gap-1 rounded border border-(--markdown-border) bg-(--markdown-block-bg) px-2 py-0.5 text-xs text-(--markdown-marker)"
                title={t('markdown.blockedExternalImage')}
            >
                {alt ? `[${alt}]` : `[${t('markdown.blockedExternalImage')}]`}
            </span>
        );
    }
    return (
        <img
            src={src}
            alt={alt || ''}
            className="my-3 max-w-full rounded-[calc(var(--panel-radius)*0.75)] border border-(--markdown-border)"
        />
    );
};

// Lazy-load Prism + grammars + oneDark only when a completed, visible code block needs highlighting.
type SyntaxHighlighterModule = typeof import('./SyntaxHighlighter');
let loadedHighlighterModule: SyntaxHighlighterModule | null = null;
let highlighterLoadPromise: Promise<SyntaxHighlighterModule> | null = null;

function loadSyntaxHighlighter(): Promise<SyntaxHighlighterModule> {
    if (loadedHighlighterModule) {
        return Promise.resolve(loadedHighlighterModule);
    }
    if (!highlighterLoadPromise) {
        highlighterLoadPromise = import('./SyntaxHighlighter')
            .then((mod) => {
                loadedHighlighterModule = mod;
                return mod;
            })
            .catch((error) => {
                highlighterLoadPromise = null;
                throw error;
            });
    }
    return highlighterLoadPromise;
}

// Stable style objects - defined outside to prevent recreation
const codeBlockCustomStyle = {
    margin: 0,
    background: 'transparent',
    padding: '0.75rem 1rem',
};

const codeTagStyle = {
    fontFamily: 'var(--font-mono)',
};

interface CodeBlockProps {
    language: string;
    value: string;
}

const MAX_HIGHLIGHTED_CODE_CHARACTERS = 20_000;
const MAX_HIGHLIGHTED_CODE_LINES = 600;
const syntaxHighlightQueue = new Map<number, () => void>();
let nextSyntaxHighlightTaskId = 1;
let syntaxHighlightQueueScheduled = false;

function scheduleNextSyntaxHighlight(): void {
    if (syntaxHighlightQueueScheduled || syntaxHighlightQueue.size === 0) {
        return;
    }
    syntaxHighlightQueueScheduled = true;

    const runNext = () => {
        syntaxHighlightQueueScheduled = false;
        const nextTask = syntaxHighlightQueue.entries().next().value as [number, () => void] | undefined;
        if (!nextTask) {
            return;
        }
        const [taskId, task] = nextTask;
        syntaxHighlightQueue.delete(taskId);
        task();
        scheduleNextSyntaxHighlight();
    };

    const idleScheduler = window as unknown as {
        requestIdleCallback?: (callback: IdleRequestCallback, options?: IdleRequestOptions) => number;
    };
    if (typeof idleScheduler.requestIdleCallback === 'function') {
        idleScheduler.requestIdleCallback(runNext, { timeout: 1_000 });
        return;
    }
    globalThis.setTimeout(runNext, 200);
}

function enqueueSyntaxHighlight(task: () => void): () => void {
    const taskId = nextSyntaxHighlightTaskId;
    nextSyntaxHighlightTaskId += 1;
    syntaxHighlightQueue.set(taskId, task);
    scheduleNextSyntaxHighlight();
    return () => {
        syntaxHighlightQueue.delete(taskId);
    };
}

function exceedsHighlightBudget(value: string): boolean {
    if (value.length > MAX_HIGHLIGHTED_CODE_CHARACTERS) {
        return true;
    }
    let lines = 1;
    for (let i = 0; i < value.length; i += 1) {
        if (value.charCodeAt(i) === 10) {
            lines += 1;
            if (lines > MAX_HIGHLIGHTED_CODE_LINES) {
                return true;
            }
        }
    }
    return false;
}

interface CodeBlockShellProps {
    language: string;
    value: string;
    containerRef?: React.RefObject<HTMLDivElement | null>;
    children: React.ReactNode;
}

const CodeBlockShell: React.FC<CodeBlockShellProps> = ({ language, value, containerRef, children }) => {
    const { t } = useTranslation();
    const [copied, setCopied] = useState(false);
    const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
        return () => {
            if (copyTimerRef.current !== null) {
                clearTimeout(copyTimerRef.current);
            }
        };
    }, []);

    const handleCopy = useCallback(async () => {
        try {
            await navigator.clipboard.writeText(value);
            setCopied(true);
            if (copyTimerRef.current !== null) {
                clearTimeout(copyTimerRef.current);
            }
            copyTimerRef.current = setTimeout(() => {
                copyTimerRef.current = null;
                setCopied(false);
            }, 2000);
        } catch (err) {
            console.error('Failed to copy code:', err);
        }
    }, [value]);

    const displayLanguage = language || 'text';

    return (
        <div
            ref={containerRef}
            className="group relative my-3 overflow-hidden rounded-[calc(var(--panel-radius)*0.75)] border border-(--markdown-border) bg-(--markdown-block-bg)"
        >
            <div className="flex items-center justify-between border-b border-(--markdown-border) px-3 py-1.5" style={{ backgroundColor: 'var(--markdown-block-header-bg)' }}>
                <span className="text-[10px] font-mono uppercase tracking-wider text-(--markdown-marker)">
                    {displayLanguage}
                </span>
                <button
                    type="button"
                    onClick={handleCopy}
                    className="flex items-center gap-1 rounded px-2 py-0.5 text-[10px] text-(--markdown-marker) transition-colors hover:text-(--markdown-heading)"
                    style={{ backgroundColor: copied ? 'color-mix(in srgb, var(--accent-ai) 14%, transparent)' : undefined }}
                    title={t('common.copy')}
                >
                    {copied ? (
                        <>
                            <Check aria-hidden="true" className="h-3 w-3 text-(--markdown-link)" />
                            <span className="text-(--markdown-link)">{t('common.copied')}</span>
                        </>
                    ) : (
                        <>
                            <Copy aria-hidden="true" className="h-3 w-3" />
                            <span>{t('common.copy')}</span>
                        </>
                    )}
                </button>
            </div>
            <div className="overflow-x-auto">
                {children}
            </div>
        </div>
    );
};

// Streaming-aware, visibility-gated, lazy-loaded CodeBlock.
// Plain <pre><code> uses the exact same padding, font-size, line-height, and
// whitespace rules as Prism so activating highlighting causes zero height jump.
const CodeBlock = React.memo<CodeBlockProps>(({ language, value }) => {
    const { isStreaming, disableSyntaxHighlight } = useContext(MarkdownRenderContext);
    const containerRef = useRef<HTMLDivElement>(null);
    const [isVisible, setIsVisible] = useState(() => typeof IntersectionObserver === 'undefined');
    const [highlighterMod, setHighlighterMod] = useState<SyntaxHighlighterModule | null>(
        () => loadedHighlighterModule,
    );
    const [shouldHighlight, setShouldHighlight] = useState(false);

    const canHighlight = !isStreaming
        && !disableSyntaxHighlight
        && Boolean(language)
        && language !== 'text'
        && !exceedsHighlightBudget(value);

    useEffect(() => {
        if (!canHighlight || isVisible || typeof IntersectionObserver === 'undefined') {
            return;
        }
        const element = containerRef.current;
        if (!element) {
            return;
        }
        const observer = new IntersectionObserver(
            (entries) => {
                if (entries.some((entry) => entry.isIntersecting)) {
                    setIsVisible(true);
                    observer.disconnect();
                }
            },
            { rootMargin: '240px 0px' },
        );
        observer.observe(element);
        return () => observer.disconnect();
    }, [canHighlight, isVisible]);

    useEffect(() => {
        if (!canHighlight || !isVisible) {
            setShouldHighlight(false);
            return;
        }

        let cancelled = false;
        const cancelQueued = enqueueSyntaxHighlight(() => {
            if (cancelled) {
                return;
            }
            if (loadedHighlighterModule) {
                setHighlighterMod(loadedHighlighterModule);
                setShouldHighlight(true);
                return;
            }
            void loadSyntaxHighlighter()
                .then((mod) => {
                    if (!cancelled) {
                        setHighlighterMod(mod);
                        setShouldHighlight(true);
                    }
                })
                .catch((error) => {
                    console.warn('[MarkdownRenderer] Failed to load syntax highlighter:', error);
                });
        });

        return () => {
            cancelled = true;
            cancelQueued();
        };
    }, [canHighlight, isVisible, language, value]);

    const Highlighter = highlighterMod?.SyntaxHighlighter;

    return (
        <CodeBlockShell language={language} value={value} containerRef={containerRef}>
            {shouldHighlight && Highlighter && highlighterMod ? (
                <Highlighter
                    language={language}
                    style={highlighterMod.syntaxHighlighterTheme}
                    customStyle={codeBlockCustomStyle}
                    codeTagProps={{ style: codeTagStyle }}
                >
                    {value}
                </Highlighter>
            ) : (
                <pre
                    className="m-0 bg-transparent text-(--markdown-body)"
                    style={{
                        padding: '0.75rem 1rem',
                        fontSize: '0.92em',
                        lineHeight: '1.5',
                    }}
                >
                    <code style={codeTagStyle}>{value}</code>
                </pre>
            )}
        </CodeBlockShell>
    );
});
CodeBlock.displayName = 'CodeBlock';

// Simple inline code - no need for heavy memoization
const InlineCode: React.FC<{ children: React.ReactNode }> = ({ children }) => (
    <code
        className="inline-block px-1.5 py-0.5 rounded text-[0.92em] font-mono align-baseline"
        style={{
            backgroundColor: 'var(--markdown-inline-code-bg)',
            color: 'var(--markdown-inline-code-fg)',
            border: '1px solid color-mix(in srgb, var(--markdown-inline-code-fg) 14%, var(--markdown-border))',
            boxShadow: 'inset 0 1px 0 color-mix(in srgb, var(--fg-bright) 18%, transparent)',
        }}
    >
        {children}
    </code>
);

// Stable remark plugins array - shared across streaming and static rendering
// so line breaks, GFM tables, and formatting never jump when a stream finishes.
const remarkPlugins = [remarkGfm, remarkBreaks];

// Stable components object - defined outside to prevent recreation on every render.
const markdownComponents = {
    code({ className, children }: { className?: string; children?: React.ReactNode }) {
        const match = /language-(\w+)/.exec(className || '');
        const language = match ? match[1] : '';
        const value = String(children).replace(/\n$/, '');
        const isCodeBlock = Boolean(match) || value.includes('\n');

        if (isCodeBlock) {
            return <CodeBlock language={language} value={value} />;
        }

        return <InlineCode>{children}</InlineCode>;
    },

    p({ children }: { children?: React.ReactNode }) {
        return (
            <p className="text-[1em] font-medium text-(--markdown-body) leading-relaxed my-2 first:mt-0 last:mb-0">
                {children}
            </p>
        );
    },

    h1({ children }: { children?: React.ReactNode }) {
        return (
            <h1 className="text-[1.25em] font-semibold text-(--markdown-heading) mt-4 mb-2 first:mt-0 border-b border-(--markdown-border) pb-1">
                {children}
            </h1>
        );
    },
    h2({ children }: { children?: React.ReactNode }) {
        return (
            <h2 className="text-[1.15em] font-semibold text-(--markdown-heading) mt-4 mb-2 first:mt-0 border-b border-(--markdown-border) pb-1">
                {children}
            </h2>
        );
    },
    h3({ children }: { children?: React.ReactNode }) {
        return (
            <h3 className="text-[1.08em] font-semibold text-(--markdown-heading) mt-3 mb-1.5 first:mt-0">
                {children}
            </h3>
        );
    },
    h4({ children }: { children?: React.ReactNode }) {
        return (
            <h4 className="text-[1em] font-semibold text-(--markdown-heading) mt-2 mb-1 first:mt-0">
                {children}
            </h4>
        );
    },

    ul({ children }: { children?: React.ReactNode }) {
        return (
            <ul className="my-2 ml-4 space-y-1 list-disc marker:text-(--markdown-marker)">
                {children}
            </ul>
        );
    },
    ol({ children }: { children?: React.ReactNode }) {
        return (
            <ol className="my-2 ml-4 space-y-1 list-decimal marker:text-(--markdown-marker)">
                {children}
            </ol>
        );
    },
    li({ children }: { children?: React.ReactNode }) {
        return (
            <li className="text-[1em] font-medium text-(--markdown-body) leading-relaxed pl-1">
                {children}
            </li>
        );
    },

    a({ href, children }: { href?: string; children?: React.ReactNode }) {
        return <SafeMarkdownLink href={href}>{children}</SafeMarkdownLink>;
    },

    strong({ children }: { children?: React.ReactNode }) {
        return <strong className="font-semibold text-(--markdown-strong)">{children}</strong>;
    },

    em({ children }: { children?: React.ReactNode }) {
        return <em className="italic text-(--markdown-body)">{children}</em>;
    },

    blockquote({ children }: { children?: React.ReactNode }) {
        return (
            <blockquote className="my-3 pl-3 border-l-2 text-(--markdown-body) italic" style={{ borderLeftColor: 'color-mix(in srgb, var(--markdown-link) 50%, transparent)' }}>
                {children}
            </blockquote>
        );
    },

    hr() {
        return <hr className="my-4 border-(--markdown-border)" />;
    },

    table({ children }: { children?: React.ReactNode }) {
        return (
            <div className="my-3 overflow-x-auto rounded-[calc(var(--panel-radius)*0.75)] border border-(--markdown-border)">
                <table className="w-full text-[1em]">
                    {children}
                </table>
            </div>
        );
    },
    thead({ children }: { children?: React.ReactNode }) {
        return (
            <thead className="border-b border-(--markdown-border)" style={{ backgroundColor: 'var(--markdown-block-header-bg)' }}>
                {children}
            </thead>
        );
    },
    tbody({ children }: { children?: React.ReactNode }) {
        return <tbody className="divide-y divide-(--markdown-border)">{children}</tbody>;
    },
    tr({ children }: { children?: React.ReactNode }) {
        return (
            <tr className="transition-colors hover:bg-(--markdown-table-hover)">
                {children}
            </tr>
        );
    },
    th({ children }: { children?: React.ReactNode }) {
        return (
            <th className="px-3 py-2 text-left font-semibold text-(--markdown-heading)">
                {children}
            </th>
        );
    },
    td({ children }: { children?: React.ReactNode }) {
        return (
            <td className="px-3 py-2 text-(--markdown-body)">
                {children}
            </td>
        );
    },

    img({ src, alt }: { src?: string; alt?: string }) {
        return <SafeMarkdownImage src={src} alt={alt} />;
    },
    source() {
        return null;
    },
};

const unifiedStreamdownComponents = {
    ...markdownComponents,
    pre({ children }: { children?: React.ReactNode }) {
        return <>{children}</>;
    },
    inlineCode({ children }: { children?: React.ReactNode }) {
        return <InlineCode>{children}</InlineCode>;
    },
} as StreamdownComponents;

const streamdownControls = {
    code: { copy: true, download: false },
    table: { copy: false, download: false },
    mermaid: false,
} as const satisfies ControlsConfig;

const reasoningStreamdownControls = false satisfies ControlsConfig;

const reasoningRemendOptions = {
    inlineCode: false,
    images: false,
    inlineKatex: false,
    linkMode: 'text-only',
} as const satisfies NonNullable<StreamdownProps['remend']>;

const ExternalLinkConfirmModal: React.FC<{
    url: string | null;
    onClose: () => void;
}> = ({ url, onClose }) => {
    const { t } = useTranslation();
    return (
        <ConfirmModal
            isOpen={url !== null}
            title={t('markdown.externalLinkTitle')}
            message={
                <div className="space-y-2">
                    <p>{t('markdown.externalLinkMessage')}</p>
                    {url && (
                        <code className="block max-h-32 overflow-auto break-all rounded border border-(--border-subtle) bg-(--bg-editor) px-2.5 py-1.5 font-mono text-xs text-(--fg-primary)">
                            {url}
                        </code>
                    )}
                </div>
            }
            confirmLabel={t('markdown.openLink')}
            onCancel={onClose}
            onConfirm={() => {
                if (url) {
                    openConfirmedExternalUrl(url);
                }
                onClose();
            }}
        />
    );
};

const MarkdownRendererComponent: React.FC<MarkdownRendererProps> = ({ content, className = '' }) => {
    const [pendingExternalUrl, setPendingExternalUrl] = useState<string | null>(null);
    const contextValue = useMemo<MarkdownRenderContextValue>(() => ({
        isStreaming: false,
        disableSyntaxHighlight: false,
        onRequestExternalLink: setPendingExternalUrl,
    }), []);

    return (
        <MarkdownRenderContext.Provider value={contextValue}>
            <div className={`markdown-content select-text ${className}`} style={{ fontSize: 'var(--markdown-font-size, var(--editor-content-font-size, 14px))' }}>
                <Streamdown
                    mode="static"
                    remarkPlugins={remarkPlugins}
                    components={unifiedStreamdownComponents}
                    controls={streamdownControls}
                    animated={false}
                    isAnimating={false}
                    lineNumbers={false}
                    parseIncompleteMarkdown={false}
                >
                    {content}
                </Streamdown>
                <ExternalLinkConfirmModal
                    url={pendingExternalUrl}
                    onClose={() => setPendingExternalUrl(null)}
                />
            </div>
        </MarkdownRenderContext.Provider>
    );
};

const StreamingMarkdownRendererComponent: React.FC<MarkdownRendererProps> = ({
    content,
    className = '',
    profile = 'default',
    mode = 'streaming',
}) => {
    const [pendingExternalUrl, setPendingExternalUrl] = useState<string | null>(null);
    const isReasoning = profile === 'reasoning';
    const isStreaming = mode === 'streaming';
    const effectiveControls = isReasoning ? reasoningStreamdownControls : streamdownControls;
    const remend = isReasoning ? reasoningRemendOptions : undefined;
    const contextValue = useMemo<MarkdownRenderContextValue>(() => ({
        isStreaming,
        disableSyntaxHighlight: isReasoning,
        onRequestExternalLink: setPendingExternalUrl,
    }), [isReasoning, isStreaming]);
    const parseMarkdownBlocksIncrementally = useMemo(
        () => createIncrementalMarkdownBlockParser(parseMarkdownIntoBlocks),
        [],
    );

    useEffect(() => {
        if (!isStreaming) {
            parseMarkdownBlocksIncrementally.reset();
        }
    }, [isStreaming, parseMarkdownBlocksIncrementally]);

    return (
        <MarkdownRenderContext.Provider value={contextValue}>
            <div className={`markdown-content select-text ${className}`} style={{ fontSize: 'var(--markdown-font-size, var(--editor-content-font-size, 14px))' }}>
                <Streamdown
                    mode={mode}
                    remarkPlugins={remarkPlugins}
                    components={unifiedStreamdownComponents}
                    controls={effectiveControls}
                    animated={false}
                    isAnimating={false}
                    lineNumbers={false}
                    parseIncompleteMarkdown={isStreaming}
                    parseMarkdownIntoBlocksFn={isStreaming ? parseMarkdownBlocksIncrementally : undefined}
                    remend={remend}
                >
                    {content}
                </Streamdown>
                <ExternalLinkConfirmModal
                    url={pendingExternalUrl}
                    onClose={() => setPendingExternalUrl(null)}
                />
            </div>
        </MarkdownRenderContext.Provider>
    );
};

// Custom comparison - only re-render if content or render mode actually changed
export const MarkdownRenderer = React.memo(MarkdownRendererComponent, (prevProps, nextProps) => (
    prevProps.content === nextProps.content && prevProps.className === nextProps.className
));
export const StreamingMarkdownRenderer = React.memo(StreamingMarkdownRendererComponent, (prevProps, nextProps) => (
    prevProps.content === nextProps.content
    && prevProps.className === nextProps.className
    && prevProps.profile === nextProps.profile
    && prevProps.mode === nextProps.mode
));
