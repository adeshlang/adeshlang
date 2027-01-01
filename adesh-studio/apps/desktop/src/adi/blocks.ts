export interface AdiSegment {
  readonly kind: 'text' | 'code';
  readonly content: string;
  readonly lang?: string;
}

/**
 * Splits an answer into prose and fenced code. A fence that is still open is
 * code too, so a block shows as code while it is being written.
 */
export function parseAdiSegments(input: string): AdiSegment[] {
  const segments: AdiSegment[] = [];
  let text: string[] = [];
  let code: string[] | null = null;
  let fence = '', lang = '', indent = 0;
  const endText = () => {
    const content = text.join('\n').trim();
    if (content) segments.push({ kind: 'text', content });
    text = [];
  };
  const endCode = () => {
    segments.push({ kind: 'code', lang: lang || 'text', content: code!.join('\n') });
    code = null;
  };
  for (const line of input.replace(/\r\n/g, '\n').split('\n')) {
    const mark = /^(\s*)(`{3,})\s*([\w.+#-]*)\s*$/.exec(line);
    if (code === null) {
      if (!mark) { text.push(line); continue; }
      endText();
      [indent, fence, lang] = [mark[1].length, mark[2], mark[3]];
      code = [];
    } else if (mark && !mark[3] && mark[2].length >= fence.length) endCode();
    // A block inside a list item is indented as a whole.
    else code.push(line.slice(0, indent).trim() === '' ? line.slice(indent) : line);
  }
  if (code !== null) endCode();
  endText();
  return segments;
}

/** What a question asks ADI to do with the open file. */
export type AdiTask = 'explain' | 'fix' | 'review' | 'optimize' | 'refactor' | 'document' | 'test';

const WHOLE_FILE = 'Then give the complete new file in one `adesh` block, with nothing left out.';

export const ADI_TASKS: Record<AdiTask, { label: string; prompt: string; editsFile: boolean }> = {
  explain: { label: 'Explain', prompt: 'Explain what this code does, then point out anything that is easy to get wrong.', editsFile: false },
  fix: { label: 'Fix', prompt: `Fix the problems in this file. Change as little as possible. Say in one line what each fix does. ${WHOLE_FILE}`, editsFile: true },
  review: { label: 'Review', prompt: 'Review this code. List real problems first, most serious first, each with its line and a fix. Say so if you find none.', editsFile: false },
  optimize: { label: 'Optimize', prompt: `Make this code faster without changing what it does. Say what was slow and why. ${WHOLE_FILE}`, editsFile: true },
  refactor: { label: 'Refactor', prompt: `Make this code simpler and easier to read without changing what it does. Say what you changed. ${WHOLE_FILE}`, editsFile: true },
  document: { label: 'Document', prompt: `Add short documentation comments where they help a reader. Do not change any code. ${WHOLE_FILE}`, editsFile: true },
  test: { label: 'Write tests for', prompt: 'Write tests for this code with `test fn`, covering normal use and edge cases. Give only the tests, in one `adesh` block.', editsFile: false },
};

export type AdiSlash =
  | { readonly cmd: string; readonly label: string; readonly task: AdiTask }
  | { readonly cmd: string; readonly label: string; readonly tool: string; readonly subcommand?: string }
  | { readonly cmd: string; readonly label: string; readonly action: 'new' };

export const ADI_SLASH_COMMANDS: readonly AdiSlash[] = [
  { cmd: '/explain', label: 'Explain the code', task: 'explain' },
  { cmd: '/fix', label: 'Fix the problems', task: 'fix' },
  { cmd: '/review', label: 'Review for bugs', task: 'review' },
  { cmd: '/optimize', label: 'Make it faster', task: 'optimize' },
  { cmd: '/refactor', label: 'Make it simpler', task: 'refactor' },
  { cmd: '/doc', label: 'Add documentation', task: 'document' },
  { cmd: '/test', label: 'Write tests', task: 'test' },
  { cmd: '/diagnose', label: 'Compiler diagnostics (no model)', tool: 'intel', subcommand: 'explain' },
  { cmd: '/security', label: 'Security scan (no model)', tool: 'security_scan' },
  { cmd: '/ownership', label: 'Ownership report (no model)', tool: 'intel', subcommand: 'ownership' },
  { cmd: '/new', label: 'Start a new chat', action: 'new' },
];

/** Names the request first, so that chats are easy to tell apart. */
export function taskQuestion(task: AdiTask, about: string, extra = ''): string {
  return [`${ADI_TASKS[task].label} ${about}.`, ADI_TASKS[task].prompt, extra].filter(Boolean).join('\n\n');
}

/** A question as the chat shows it: without the instructions of a built-in request. */
export function shownQuestion(question: string): string {
  const task = Object.values(ADI_TASKS).find(t => question.includes(`\n\n${t.prompt}`));
  return task ? question.replace(`\n\n${task.prompt}`, '') : question;
}
