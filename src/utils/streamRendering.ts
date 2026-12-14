const NORMAL_STREAM_RENDER_INTERVAL_MS = 100;
const LONG_STREAM_RENDER_INTERVAL_MS = 160;
const VERY_LONG_STREAM_RENDER_INTERVAL_MS = 250;
const LONG_STREAM_CHARACTER_THRESHOLD = 12_000;
const VERY_LONG_STREAM_CHARACTER_THRESHOLD = 48_000;

/**
 * Re-render short responses at 10 fps, then progressively reduce the cadence
 * as reparsing and laying out the accumulated Markdown becomes more expensive.
 * Completion is flushed separately and is never delayed by this interval.
 */
export function getStreamRenderIntervalMs(
    contentLength: number,
    reasoningLength: number,
): number {
    const accumulatedLength = Math.max(0, contentLength) + Math.max(0, reasoningLength);
    if (accumulatedLength >= VERY_LONG_STREAM_CHARACTER_THRESHOLD) {
        return VERY_LONG_STREAM_RENDER_INTERVAL_MS;
    }
    if (accumulatedLength >= LONG_STREAM_CHARACTER_THRESHOLD) {
        return LONG_STREAM_RENDER_INTERVAL_MS;
    }
    return NORMAL_STREAM_RENDER_INTERVAL_MS;
}

type MarkdownBlockParser = (markdown: string) => string[];
export type IncrementalMarkdownBlockParser = MarkdownBlockParser & {
    reset: () => void;
};

const REFERENCE_DEFINITION_RE = /^[ \t]{0,3}\[[^\]]+\]:/m;

/**
 * Streamdown keeps completed blocks mounted, but its default block splitter
 * still tokenizes the entire accumulated response on every chunk. Preserve the
 * verified stable prefix and only split the mutable tail of an append-heavy
 * stream. If remend or an edit changes an earlier block, progressively back off
 * to a matching boundary and finally to a full parse.
 */
export function createIncrementalMarkdownBlockParser(
    parseMarkdownIntoBlocks: MarkdownBlockParser,
): IncrementalMarkdownBlockParser {
    let previousBlocks: string[] = [];
    let stableBlockCount = 0;
    let stablePrefix = '';

    const reset = () => {
        previousBlocks = [];
        stableBlockCount = 0;
        stablePrefix = '';
    };

    const updateCache = (blocks: string[], retainedStableBlockCount = 0) => {
        const nextStableBlockCount = Math.max(0, blocks.length - 1);
        if (
            retainedStableBlockCount > 0
            && nextStableBlockCount >= retainedStableBlockCount
            && retainedStableBlockCount === stableBlockCount
        ) {
            stablePrefix += blocks
                .slice(retainedStableBlockCount, nextStableBlockCount)
                .join('');
        } else {
            stablePrefix = blocks.slice(0, nextStableBlockCount).join('');
        }
        stableBlockCount = nextStableBlockCount;
        previousBlocks = blocks;
    };

    const parse = ((markdown: string) => {
        const normalized = markdown.includes('\r')
            ? markdown.replace(/\r\n?/g, '\n')
            : markdown;

        // Reference-style link/footnote definitions (`[1]: https://...`, `[^1]: ...`)
        // must be parsed together with earlier paragraphs so cross-block references resolve.
        if (REFERENCE_DEFINITION_RE.test(normalized)) {
            reset();
            return [normalized];
        }

        if (stableBlockCount > 0 && normalized.startsWith(stablePrefix)) {
            const tailBlocks = parseMarkdownIntoBlocks(normalized.slice(stablePrefix.length));
            const blocks = [
                ...previousBlocks.slice(0, stableBlockCount),
                ...tailBlocks,
            ];
            updateCache(blocks, stableBlockCount);
            return blocks;
        }

        // An incomplete construct can occasionally make remend revise more
        // than the final block. Step backward over cumulative block lengths
        // in O(B) instead of rebuilding slices with `.join('')` in O(B^2).
        let candidateLength = stablePrefix.length;
        for (let retainedBlockCount = stableBlockCount - 1; retainedBlockCount > 0; retainedBlockCount -= 1) {
            candidateLength -= previousBlocks[retainedBlockCount].length;
            const prefix = stablePrefix.slice(0, candidateLength);
            if (!normalized.startsWith(prefix)) {
                continue;
            }

            const blocks = [
                ...previousBlocks.slice(0, retainedBlockCount),
                ...parseMarkdownIntoBlocks(normalized.slice(prefix.length)),
            ];
            stableBlockCount = retainedBlockCount;
            stablePrefix = prefix;
            updateCache(blocks, retainedBlockCount);
            return blocks;
        }

        const blocks = parseMarkdownIntoBlocks(normalized);
        stableBlockCount = 0;
        stablePrefix = '';
        updateCache(blocks);
        return blocks;
    }) as IncrementalMarkdownBlockParser;

    parse.reset = reset;
    return parse;
}
