/* SPDX-License-Identifier: GPL-3.0-or-later */

// Runs data/20-gnome-setup.rules with a stubbed `polkit` object and checks
// which sessions it authorizes. Usage: node tests/polkit-rules.js [RULES_FILE]

'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const MARKER = '/run/gnomeos/is-live';
const LIVE_USER = 'liveuser';
const SETUP_GROUP = 'gnome-initial-setup';
const ACTIONS = [
    'io.systemd.sysinstall.Run',
    'io.systemd.sysinstall.ListCandidateDevices',
    'io.systemd.cryptenroll.enroll',
    'io.systemd.cryptenroll.list-slots',
];
// These give access to whole disks, so they need a live system for everyone
const UDISKS_ACTIONS = [
    'org.freedesktop.udisks2.open-device',
    'org.freedesktop.udisks2.open-device-system',
];

const rulesFile = process.argv[2] ||
    path.join(__dirname, '..', 'data', '20-gnome-setup.rules');

function check(actionId, { user, groups = [], active = true, local = true, marker }) {
    const rules = [];
    const polkit = {
        Result: { YES: 'yes' },
        addRule: rule => rules.push(rule),
        spawn: argv => {
            assert.strictEqual(argv[argv.length - 1], MARKER);
            if (!marker)
                throw new Error('No such file or directory');
            return '';
        },
    };
    vm.runInNewContext(fs.readFileSync(rulesFile, 'utf8'), { polkit }, { filename: rulesFile });
    assert.strictEqual(rules.length, 1);

    const subject = { user, groups, active, local, isInGroup: group => groups.includes(group) };
    return rules[0]({ id: actionId }, subject);
}

const live = { user: LIVE_USER, marker: true };
const setup = { user: 'setup', groups: [SETUP_GROUP], marker: false };

const cases = [
    ['live user, marker', live, 'yes'],
    ['other user, marker', { ...live, user: 'alice' }, undefined],
    ['live user, no marker', { ...live, marker: false }, undefined],
    ['live user, inactive', { ...live, active: false }, undefined],
    ['live user, remote', { ...live, local: false }, undefined],
    ['setup group, no marker', setup, 'yes'],
    ['setup group, marker', { ...setup, marker: true }, 'yes'],
    ['setup group, inactive', { ...setup, active: false }, undefined],
    ['setup group, remote', { ...setup, local: false }, undefined],
];

const udisksCases = [
    ['live user, marker', live, 'yes'],
    ['setup group, marker', { ...setup, marker: true }, 'yes'],
    ['setup group, no marker', setup, undefined],
    ['live user, no marker', { ...live, marker: false }, undefined],
    ['other user, marker', { ...live, user: 'alice' }, undefined],
    ['live user, inactive', { ...live, active: false }, undefined],
    ['live user, remote', { ...live, local: false }, undefined],
    ['setup group, inactive', { ...setup, marker: true, active: false }, undefined],
    ['setup group, remote', { ...setup, marker: true, local: false }, undefined],
];

let failed = 0;
function expect(name, action, subject, expected) {
    const result = check(action, subject);
    const ok = result === expected;
    if (!ok)
        failed++;
    console.log(`${ok ? 'ok' : 'FAILED'} - ${name}: ${action} -> ${result}` +
        (ok ? '' : ` (expected ${expected})`));
}

for (const [name, subject, expected] of cases) {
    for (const action of ACTIONS)
        expect(name, action, subject, expected);
}
for (const [name, subject, expected] of udisksCases) {
    for (const action of UDISKS_ACTIONS)
        expect(name, action, subject, expected);
}
expect('live user, unrelated action', 'org.example.other', live, undefined);
expect('setup group, unrelated action', 'org.example.other', setup, undefined);

process.exit(failed ? 1 : 0);
