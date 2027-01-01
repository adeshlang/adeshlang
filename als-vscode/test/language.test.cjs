const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');

const read = file => JSON.parse(fs.readFileSync(path.join(__dirname, '..', file), 'utf8'));
const grammar = read('syntaxes/adesh.tmLanguage.json');

function matches(rules, text) {
    return rules.patterns.find(rule => rule.match && new RegExp(rule.match).exec(text)?.[0] === text)?.name;
}

test('every keyword of the compiler is highlighted and no other word is', () => {
    const { keywords } = read('../als/data/language_catalog.json');
    const inContext = { compile: 'compile(f) {', runtime: 'runtime(f) {', typecheck: 'typecheck(f) {', emit: 'emit(f) {', require: 'require unsafe' };
    const { keywords: words, types } = grammar.repository;
    const { members } = grammar.repository;
    assert.ok(new RegExp(members.patterns[0].match).test('call.proceed()'));
    for (const keyword of keywords.filter(word => word !== 'proceed')) {
        const text = Object.hasOwn(inContext, keyword) ? inContext[keyword] : keyword;
        const hit = [...words.patterns, ...types.patterns].some(rule => {
            const found = new RegExp(rule.match).exec(text);
            return found?.[0] === keyword;
        });
        assert.ok(hit, `${keyword} is not highlighted`);
    }
    for (const word of ['mut', 'yield', 'where', 'is', 'function', 'var', 'finally', 'switch', 'panic', 'owned', 'borrowed']) {
        assert.equal(matches(words, word) ?? matches(types, word), undefined, `${word} is not a keyword`);
    }
});

test('the problem matcher reads what the compiler prints', () => {
    const [header, place] = read('package.json').contributes.problemMatchers[0].pattern.map(p => new RegExp(p.regexp));
    const [, severity, code, message] = header.exec("error[AD0002]: Expect expression at ';'");
    assert.deepEqual([severity, code, message], ['error', 'AD0002', "Expect expression at ';'"]);
    const coloured = header.exec('\x1b[1;31merror\x1b[0m: something failed');
    assert.deepEqual([coloured[1], coloured[3]], ['error', 'something failed']);
    assert.deepEqual(place.exec('  --> /a b/bad.adesh:1:9').slice(1), ['/a b/bad.adesh', '1', '9']);
});
