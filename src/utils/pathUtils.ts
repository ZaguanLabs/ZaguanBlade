export function getPathSeparator(path: string): '/' | '\\' {
    if (/^[a-zA-Z]:\\/.test(path) || path.startsWith('\\\\')) {
        return '\\';
    }
    if (path.includes('\\') && !path.includes('/')) {
        return '\\';
    }
    return '/';
}

export function stripTrailingSeparators(path: string): string {
    if (!path) return '';
    if (/^[a-zA-Z]:[\\/]+$/.test(path)) {
        return path.slice(0, 3);
    }
    if (/^\/+$/.test(path)) {
        return '/';
    }
    return path.replace(/[\\/]+$/, '');
}

export function getBaseName(path: string): string {
    const normalized = stripTrailingSeparators(path);
    if (!normalized || normalized === '/' || /^[a-zA-Z]:[\\/]$/.test(normalized)) {
        return '';
    }
    const lastSep = Math.max(normalized.lastIndexOf('/'), normalized.lastIndexOf('\\'));
    return lastSep === -1 ? normalized : normalized.slice(lastSep + 1);
}

export function getParentPath(path: string): string {
    const normalized = stripTrailingSeparators(path);
    if (!normalized) return '';
    if (normalized === '/' || /^[a-zA-Z]:[\\/]$/.test(normalized)) {
        return normalized;
    }
    const lastSep = Math.max(normalized.lastIndexOf('/'), normalized.lastIndexOf('\\'));
    if (lastSep === -1) {
        return '';
    }
    if (lastSep === 0) {
        return '/';
    }
    if (lastSep === 2 && /^[a-zA-Z]:/.test(normalized)) {
        return normalized.slice(0, 3);
    }
    return normalized.slice(0, lastSep);
}

export function joinPath(parent: string, name: string): string {
    if (!parent) return name;
    if (!name) return parent;
    const sep = getPathSeparator(parent);
    const cleanName = name.replace(/^[\\/]+/, '');
    if (parent.endsWith('/') || parent.endsWith('\\')) {
        return `${parent}${cleanName}`;
    }
    return `${parent}${sep}${cleanName}`;
}

export function getAncestorPaths(path: string): string[] {
    const ancestors: string[] = [];
    let current = stripTrailingSeparators(path);
    if (!current) return ancestors;

    while (true) {
        const parent = getParentPath(current);
        if (!parent || parent === current) {
            break;
        }
        ancestors.push(parent);
        current = parent;
    }

    ancestors.reverse();
    return ancestors;
}

export function normalizePosixPath(path: string): string {
    const replaced = path.replace(/\\/g, '/');
    if (replaced === '/' || /^[a-zA-Z]:\/$/.test(replaced)) {
        return replaced;
    }
    return replaced.replace(/\/+$/, '');
}

export function isSameOrDescendantPath(candidate: string, ancestor: string): boolean {
    const normCandidate = normalizePosixPath(candidate);
    const normAncestor = normalizePosixPath(ancestor);
    if (!normCandidate || !normAncestor) return false;
    if (normCandidate === normAncestor) return true;
    const prefix = normAncestor.endsWith('/') ? normAncestor : `${normAncestor}/`;
    return normCandidate.startsWith(prefix);
}

export function pathsMatch(a: string, b: string): boolean {
    if (a === b) return true;
    const normA = normalizePosixPath(a);
    const normB = normalizePosixPath(b);
    if (!normA || !normB) return false;
    if (normA === normB) return true;
    const relA = normA.replace(/^\/+/, '');
    const relB = normB.replace(/^\/+/, '');
    return normA.endsWith(`/${relB}`) || normB.endsWith(`/${relA}`);
}

export function getRelativePathSegments(filePath: string, workspaceRoot?: string): string[] {
    const normFile = normalizePosixPath(filePath);
    if (!normFile) return [];

    let relative = normFile;
    if (workspaceRoot) {
        const normRoot = normalizePosixPath(workspaceRoot);
        const prefix = normRoot.endsWith('/') ? normRoot : `${normRoot}/`;
        if (normFile === normRoot) {
            relative = '';
        } else if (normFile.startsWith(prefix)) {
            relative = normFile.slice(prefix.length);
        }
    }

    return relative.split('/').filter(Boolean);
}

export function isInsideTerminalElement(target: EventTarget | null): boolean {
    if (target instanceof Element && target.closest('.xterm')) {
        return true;
    }
    if (typeof document !== 'undefined' && document.activeElement?.closest('.xterm')) {
        return true;
    }
    return false;
}

export function isEditableOrTerminalElement(target: EventTarget | null): boolean {
    if (isInsideTerminalElement(target)) {
        return true;
    }
    const element = target instanceof Element
        ? target
        : (typeof document !== 'undefined' ? document.activeElement : null);
    if (!element) {
        return false;
    }
    if (
        element instanceof HTMLInputElement
        || element instanceof HTMLTextAreaElement
        || element instanceof HTMLSelectElement
    ) {
        return true;
    }
    if (element instanceof HTMLElement && element.isContentEditable) {
        return true;
    }
    return Boolean(element.closest('[contenteditable="true"], .cm-editor, .xterm'));
}
