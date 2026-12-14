import React, { Suspense } from 'react';

export interface LazyMarkdownRendererProps {
    content: string;
    className?: string;
    profile?: 'default' | 'reasoning';
    mode?: 'streaming' | 'static';
}

const LazyStaticMarkdown = React.lazy(() =>
    import('./MarkdownRenderer').then((module) => ({ default: module.MarkdownRenderer })),
);

const LazyStreamingMarkdown = React.lazy(() =>
    import('./MarkdownRenderer').then((module) => ({ default: module.StreamingMarkdownRenderer })),
);

const PlainMarkdownFallback: React.FC<{ content: string; className?: string }> = ({ content, className = '' }) => (
    <div className={`markdown-content whitespace-pre-wrap break-words text-(--markdown-body) ${className}`}>
        {content}
    </div>
);

export const LazyMarkdownRenderer: React.FC<LazyMarkdownRendererProps> = (props) => (
    <Suspense fallback={<PlainMarkdownFallback content={props.content} className={props.className} />}>
        <LazyStaticMarkdown {...props} />
    </Suspense>
);

export const LazyStreamingMarkdownRenderer: React.FC<LazyMarkdownRendererProps> = (props) => (
    <Suspense fallback={<PlainMarkdownFallback content={props.content} className={props.className} />}>
        <LazyStreamingMarkdown {...props} />
    </Suspense>
);
