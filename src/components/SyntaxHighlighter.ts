import type {} from 'react-syntax-highlighter';
import PrismLight from 'react-syntax-highlighter/dist/esm/prism-light';
import oneDark from 'react-syntax-highlighter/dist/esm/styles/prism/one-dark';
import bash from 'react-syntax-highlighter/dist/esm/languages/prism/bash';
import cpp from 'react-syntax-highlighter/dist/esm/languages/prism/cpp';
import css from 'react-syntax-highlighter/dist/esm/languages/prism/css';
import go from 'react-syntax-highlighter/dist/esm/languages/prism/go';
import javascript from 'react-syntax-highlighter/dist/esm/languages/prism/javascript';
import json from 'react-syntax-highlighter/dist/esm/languages/prism/json';
import markdown from 'react-syntax-highlighter/dist/esm/languages/prism/markdown';
import markup from 'react-syntax-highlighter/dist/esm/languages/prism/markup';
import php from 'react-syntax-highlighter/dist/esm/languages/prism/php';
import python from 'react-syntax-highlighter/dist/esm/languages/prism/python';
import rust from 'react-syntax-highlighter/dist/esm/languages/prism/rust';
import typescript from 'react-syntax-highlighter/dist/esm/languages/prism/typescript';
import yaml from 'react-syntax-highlighter/dist/esm/languages/prism/yaml';

const languages = [
    ['bash', bash],
    ['shell', bash],
    ['sh', bash],
    ['cpp', cpp],
    ['css', css],
    ['go', go],
    ['javascript', javascript],
    ['js', javascript],
    ['jsx', javascript],
    ['json', json],
    ['markdown', markdown],
    ['md', markdown],
    ['html', markup],
    ['markup', markup],
    ['php', php],
    ['python', python],
    ['py', python],
    ['rust', rust],
    ['rs', rust],
    ['typescript', typescript],
    ['ts', typescript],
    ['tsx', typescript],
    ['yaml', yaml],
    ['yml', yaml],
] as const;

for (const [name, grammar] of languages) {
    PrismLight.registerLanguage(name, grammar);
}

const syntaxHighlighterTheme = {
    ...oneDark,
    'pre[class*="language-"]': {
        ...oneDark['pre[class*="language-"]'],
        background: 'var(--markdown-block-bg)',
        margin: 0,
        padding: '0.75rem 1rem',
        fontSize: '0.92em',
        lineHeight: '1.5',
    },
    'code[class*="language-"]': {
        ...oneDark['code[class*="language-"]'],
        background: 'transparent',
        fontSize: '0.92em',
        lineHeight: '1.5',
    },
};

export { PrismLight as SyntaxHighlighter, syntaxHighlighterTheme };
