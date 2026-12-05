// Runs the shipped polkit rule against a mocked polkit object.
// Usage: node polkit-rule-test.js <path to 20-gnome-setup.rules>

'use strict';

const fs = require('fs');
const vm = require('vm');
const assert = require('assert');

const rulePath = process.argv[2];
if (!rulePath) {
    console.error('usage: polkit-rule-test.js <rules file>');
    process.exit(2);
}

const SYSINSTALL = 'io.systemd.sysinstall.Run';
const ENROLL = 'io.systemd.cryptenroll.enroll';
const UNLISTED = 'org.freedesktop.udisks2.filesystem-mount';

// Loads the rule file into a fresh sandbox. `live` controls whether the
// /run/gnomeos/is-live probe succeeds; `spawns` counts probe attempts.
function loadRule(live) {
    const state = { rule: null, spawns: 0, probes: [] };
    const polkit = {
        Result: { YES: 'YES' },
        addRule(fn) { state.rule = fn; },
        spawn(argv) {
            state.spawns++;
            // Arrays built inside the sandbox are a different realm, so compare as JSON.
            state.probes.push(JSON.stringify(Array.from(argv)));
            if (!live) {
                throw new Error('cat: /run/gnomeos/is-live: No such file or directory');
            }
            return '';
        },
    };
    vm.runInNewContext(fs.readFileSync(rulePath, 'utf8'), { polkit });
    assert.ok(state.rule, 'rule file did not call polkit.addRule');
    return state;
}

function subject({ user = 'alice', groups = [], active = true, local = true } = {}) {
    return {
        user,
        active,
        local,
        isInGroup: (g) => groups.includes(g),
    };
}

const cases = [
    {
        name: 'live system: other local user gets no grant',
        live: true, action: SYSINSTALL, subject: subject({ user: 'alice' }),
        expect: undefined,
    },
    {
        name: 'live system: live account gets the grant',
        live: true, action: SYSINSTALL, subject: subject({ user: 'gnome-initial-setup' }),
        expect: 'YES',
    },
    {
        name: 'live system: other user gets no grant for cryptenroll',
        live: true, action: ENROLL, subject: subject({ user: 'bob' }),
        expect: undefined,
    },
    {
        name: 'not live: live account gets no grant without the probe succeeding',
        live: false, action: SYSINSTALL, subject: subject({ user: 'gnome-initial-setup' }),
        expect: undefined,
    },
    {
        name: 'group member gets the grant on a non-live system',
        live: false, action: SYSINSTALL, subject: subject({ user: 'carol', groups: ['gnome-initial-setup'] }),
        expect: 'YES',
    },
    {
        name: 'group member gets the grant on a live system',
        live: true, action: ENROLL, subject: subject({ user: 'carol', groups: ['gnome-initial-setup'] }),
        expect: 'YES',
    },
    {
        name: 'inactive live account gets no grant',
        live: true, action: SYSINSTALL, subject: subject({ user: 'gnome-initial-setup', active: false }),
        expect: undefined,
    },
    {
        name: 'remote live account gets no grant',
        live: true, action: SYSINSTALL, subject: subject({ user: 'gnome-initial-setup', local: false }),
        expect: undefined,
    },
    {
        name: 'unlisted action is not granted to the live account',
        live: true, action: UNLISTED, subject: subject({ user: 'gnome-initial-setup' }),
        expect: undefined,
    },
];

let failed = 0;
for (const c of cases) {
    try {
        const state = loadRule(c.live);
        const result = state.rule({ id: c.action }, c.subject);
        assert.strictEqual(result, c.expect);
        for (const probe of state.probes) {
            assert.strictEqual(probe, JSON.stringify(['/usr/bin/cat', '/run/gnomeos/is-live']));
        }
        console.log(`ok - ${c.name}`);
    } catch (err) {
        failed++;
        console.log(`not ok - ${c.name}: ${err.message}`);
    }
}

// The live probe must only run for the listed actions.
try {
    const state = loadRule(true);
    state.rule({ id: UNLISTED }, subject({ user: 'gnome-initial-setup' }));
    assert.strictEqual(state.spawns, 0);
    console.log('ok - live probe is not run for unlisted actions');
} catch (err) {
    failed++;
    console.log(`not ok - live probe is not run for unlisted actions: ${err.message}`);
}

if (failed) {
    console.log(`${failed} test(s) failed`);
    process.exit(1);
}
