import { describe, expect, it } from 'vitest';
import { isAllowedLocalUrl, renderMarkdownToHtml } from './markdownPreview';

describe('markdownPreview', () => {
  it('renders headings, inline formatting, task lists, and tables safely', () => {
    const html = renderMarkdownToHtml('# Title\n\nHello **Adesh** `<script>alert(1)</script>`\n\n- [x] Done\n- [ ] Todo\n\n| A | B |\n|---|---|\n| 1 | 2 |');
    expect(html).toContain('<h1>Title</h1>');
    expect(html).toContain('<strong>Adesh</strong>');
    expect(html).not.toContain('<script>');
    expect(html).toContain('checked');
    expect(html).toContain('<table>');
  });

  it('renders Mermaid flowcharts and sequence diagrams as inline SVG', () => {
    const md = '```mermaid\nflowchart LR\nA[Lexer] --> B[Parser]\n```\n\n```mermaid\nsequenceDiagram\nClient->>Server: ping\n```';
    const html = renderMarkdownToHtml(md);
    expect(html).toContain('md-mermaid-svg');
    expect(html).toContain('Lexer');
    expect(html).toContain('Parser');
    expect(html).toContain('Client');
    expect(html).toContain('ping');
  });

  it('restricts localhost preview URLs to loopback http only', () => {
    expect(isAllowedLocalUrl('http://localhost:5173')).toBe(true);
    expect(isAllowedLocalUrl('http://127.0.0.1:8080/app')).toBe(true);
    expect(isAllowedLocalUrl('https://evil.example.com')).toBe(false);
    expect(isAllowedLocalUrl('javascript:alert(1)')).toBe(false);
  });
});
