const assert = require('node:assert/strict');
const { test } = require('node:test');
const { findTests, parseTestOutput } = require('../out/testing.js');

test('tests are found with their group and position', () => {
    const found = findTests([
        'test fn adds() { let o = { a: 1 }; }',
        '// test fn commented() {}',
        'let text = "test fn quoted() {}";',
        'test group {',
        '    test fn inner() { if (true) { } }',
        '}',
        'fn testing() { }',
        'test fn last() { }',
    ].join('\n'));
    assert.deepEqual(found, [
        { name: 'adds', line: 0, character: 8 },
        { name: 'group::inner', line: 4, character: 12 },
        { name: 'last', line: 7, character: 8 },
    ]);
});

test('what the compiler prints becomes one result per test', () => {
    const results = parseTestOutput([
        '\x1b[32mPASS\x1b[0m a ... ok (2.44ms)',
        '\x1b[31mFAIL\x1b[0m b ... (1.50s) - Test failed: Assertion failed: left != right',
        '  left: 1',
        ' right: 2',
        'PASS g::c ... ok (40µs)',
        'IGNORED d - ignored by attribute/filter',
        '',
        'Test Summary:',
        '  Total: 4',
    ].join('\n'));
    assert.deepEqual(results.map(r => [r.name, r.status, r.milliseconds]), [
        ['a', 'passed', 2.44], ['b', 'failed', 1500], ['g::c', 'passed', 0.04], ['d', 'skipped', undefined],
    ]);
    assert.equal(results[1].message, 'Test failed: Assertion failed: left != right\n  left: 1\n right: 2');
});
