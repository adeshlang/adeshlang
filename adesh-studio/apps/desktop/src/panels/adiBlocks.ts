export interface AdiSegment {
  readonly kind: 'text' | 'code';
  readonly content: string;
  readonly lang?: string;
}

/**
 * Split an ADI response into plain text segments and fenced code blocks
 * so the UI can offer Copy / Insert into Editor actions on generated code.
 */
export function parseAdiSegments(input: string): AdiSegment[] {
  const segments: AdiSegment[] = [];
  const fence = /```([a-zA-Z0-9_+-]*)\r?\n([\s\S]*?)```/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = fence.exec(input)) !== null) {
    if (match.index > lastIndex) {
      const text = input.slice(lastIndex, match.index).trim();
      if (text) segments.push({ kind: 'text', content: text });
    }
    segments.push({
      kind: 'code',
      lang: match[1] || 'text',
      content: match[2].replace(/\r?\n$/, ''),
    });
    lastIndex = fence.lastIndex;
  }
  if (lastIndex < input.length) {
    const tail = input.slice(lastIndex).trim();
    if (tail) segments.push({ kind: 'text', content: tail });
  }
  return segments;
}

export const ADI_SLASH_COMMANDS = [
  { cmd: '/explain', kind: 'explain', label: 'Explain active file' },
  { cmd: '/diagnose', kind: 'diagnose', label: 'Run compiler diagnostics' },
  { cmd: '/fix', kind: 'fix', label: 'Propose compiler-checked fix' },
  { cmd: '/review', kind: 'review', label: 'Review active file' },
  { cmd: '/optimize', kind: 'optimize', label: 'Suggest optimizations' },
  { cmd: '/refactor', kind: 'refactor', label: 'Refactor active file' },
  { cmd: '/doc', kind: 'document', label: 'Generate documentation' },
  { cmd: '/security', kind: 'security_scan', label: 'Run deterministic security scan' },
  { cmd: '/ownership', kind: 'intel_ownership', label: 'Analyze ownership & borrowing' },
  { cmd: '/project', kind: 'project_analyze', label: 'Analyze workspace structure' },
  { cmd: '/status', kind: 'status', label: 'Refresh ADI engine status' },
  { cmd: '/clear', kind: 'clear', label: 'Clear chat history' },
] as const;
