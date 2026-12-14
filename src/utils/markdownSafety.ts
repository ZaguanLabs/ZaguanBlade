/**
 * Security guards for Markdown-rendered images and hyperlinks.
 *
 * - Blocks remote/network image URLs (http:, https:, //, file:, svg data URIs, etc.)
 *   to prevent zero-click tracking pixels, SSRF, and credential exfiltration.
 * - Restricts external hyperlinks to http:, https:, and mailto: (plus in-page #anchors)
 *   so javascript:, data:, file:, and unknown schemes cannot be opened.
 */

const SAFE_RASTER_DATA_IMAGE_RE = /^data:image\/(?:png|jpe?g|webp|gif);base64,[A-Za-z0-9+/=\s]+$/i;

export function isSafeMarkdownImageSrc(src: string | undefined): boolean {
    if (!src) {
        return false;
    }
    const trimmed = src.trim();
    if (!trimmed) {
        return false;
    }
    if (SAFE_RASTER_DATA_IMAGE_RE.test(trimmed)) {
        return true;
    }
    if (trimmed.startsWith('blob:')) {
        return true;
    }
    // Allow strictly same-origin absolute paths (`/assets/...`), never protocol-relative `//host/...`
    if (trimmed.startsWith('/') && !trimmed.startsWith('//') && !trimmed.includes('\\')) {
        return true;
    }
    return false;
}

export type MarkdownHrefClassification =
    | { kind: 'anchor'; url: string }
    | { kind: 'external'; url: string }
    | { kind: 'blocked' };

export function classifyMarkdownHref(href: string | undefined): MarkdownHrefClassification {
    if (!href) {
        return { kind: 'blocked' };
    }
    const trimmed = href.trim();
    if (!trimmed) {
        return { kind: 'blocked' };
    }
    if (trimmed.startsWith('#')) {
        return { kind: 'anchor', url: trimmed };
    }
    try {
        const parsed = new URL(trimmed);
        if (parsed.protocol === 'https:' || parsed.protocol === 'http:' || parsed.protocol === 'mailto:') {
            return { kind: 'external', url: parsed.toString() };
        }
        return { kind: 'blocked' };
    } catch {
        return { kind: 'blocked' };
    }
}
