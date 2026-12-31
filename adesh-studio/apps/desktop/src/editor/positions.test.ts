import { expect, it } from 'vitest';
import { offsetAt, plainHover } from './positions';

it('maps LSP UTF-16 offsets and rejects positions inside surrogate pairs', () => {
  expect(offsetAt('a😀日本\nx', 0, 3)).toBe(3);
  expect(offsetAt('a😀日本\nx', 0, 2)).toBeNull();
  expect(offsetAt('a😀日本\nx', 1, 1)).toBe(7);
  expect(offsetAt('x', 1, 0)).toBeNull();
});

it('renders server markdown as text, never executable HTML', () => {
  expect(plainHover([{ language: 'adesh', value: '<script>not executable</script>' }, 'description']))
    .toBe('<script>not executable</script>\n\ndescription');
});
