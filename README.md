# gnome-setup

> **This is a mirror.** The upstream project is
> <https://gitlab.gnome.org/Teams/STF/setup> (GNOME STF); `main` and the other
> upstream branches here are unmodified copies of it. Issues and merge requests
> belong upstream.
>
> The `bluefin` branch carries the patches that Project Bluefin's
> [Utah](https://github.com/projectbluefin/utah) and
> [Dakota](https://github.com/projectbluefin/dakota) installers build from
> (pinned by commit; `utah` is its predecessor):
>
> 1. main: Don't force demo mode and the debug overrides
> 2. crypt-enroll: Return errors instead of panicking
> 3. installer: Report failures, support a distro post-install unit
>    (`[page:installer] post-install-unit=` in `pages.conf`), enroll the
>    recovery key on the installed disk
> 4. polkit-rules: Allow listing cryptenroll keyslots
> 5. installer: Ask for a disk passphrase when there is no TPM
>    (`disk-passphrase` page, kept next to the recovery key)
> 6. recovery-key: Stop on a failed enrollment and verify the key slots
> 7. interfaces: `[page:installer] sysinstall-socket=` and
>    `cryptenroll-socket=` in `pages.conf` (probably Bluefin-specific)
> 8. sysinstall: Tell empty disks apart by their partition count (needs
>    `partitionCount` in `ListCandidateDevices`, which our systemd-sysinstall
>    adds; not on `for-upstream`)
> 9. installer: Let the user install without disk encryption (an
>    `Encrypt Disk` switch, on by default, shown when
>    `[page:installer] unencrypted-definitions=` in `pages.conf` names
>    definitions without `Encrypt=`; turned off, it skips the
>    `disk-passphrase` and `recovery-key` pages), and let the recovery key be
>    copied, saved to a file and read out group by group; not on
>    `for-upstream`
> 10. recovery-key: Show the QR code on the page under the key instead of
>     behind an icon-only button and a dialog; not on `for-upstream`
> 11. installer: Don't offer free space on a disk whose largest free region is
>     too small for the new partitions, e.g. one filled by an earlier install,
>     and say how much is needed; not on `for-upstream`
> 12. installer: Show overall, size-weighted progress across partitions, and
>     keep systemd-sysinstall's repeated progress line out of the journal; not
>     on `for-upstream`
>
> **For upstream review:** the same series, one change per commit on top of
> upstream `main`, is on the
> [`for-upstream`](https://github.com/hanthor/gnome-setup/tree/for-upstream)
> branch, open for line comments in
> [#7](https://github.com/hanthor/gnome-setup/pull/7).
>
> **These patches were written with AI assistance** and tested in Bluefin's CI.
> GNOME does not accept LLM-generated contributions, so they are not sent to
> gitlab.gnome.org as they are: they show the problems we hit and one way to
> fix them, for the maintainers to reimplement or for us to report as issues.

Setup performs two important functions:

1. It acts as a graphical OS installer, to deploy an OS image from installation
   media onto internal storage
2. It will also act as the initial-setup wizard (or "out of box experience", as
   other OSs call it) to configure a new installation of the OS. This mode isn't
   implemented yet

It's built for "OEM"-style installations, where at install time an image is just
deployed to disk and all setup happens on first boot, during initial-setup.

The installer portion is built on top of `systemd-repart`, and is designed for
systemd-style A/B partitioning, though technically it should be able to install
anything that can be deployed via `systemd-repart`. It is explicitly an anti-goal
to support more "traditional" package-based installations. The workflow looks
like this: set up the partition table, deploy the image, install a bootloader,
and finally reboot.

The initial-setup portion doesn't exist yet, but the plan is for it to eventually
be flexible enough to replace gnome-initial-setup across all the distros that
use it.

# STF Grant

So far, this has been developed as a prototype under the STF grant. Only the
installer portions of this project are planned under the STF grant. Eventually,
with more time and funding, we will implement the initial-setup too.

# Journal

`meson install` adds a drop-in that keeps systemd-sysinstall's repeated
"Installing partitions" progress line out of the journal, for these units:

- `systemd-sysinstall@.service`
- `bluefin-sysinstall@.service` (Bluefin LTS)
- `utah-sysinstall@.service` (Utah)

A distribution that serves the installer socket from a differently named unit
needs its own copy of the drop-in. The drop-in needs systemd 253 or later, and
only takes effect when it is installed in the system unit path (for example with
`--prefix=/usr`). `meson test` checks it.

# Translations

`cargo test --test translations` checks that `po/POTFILES` lists every source
file with translatable strings, that the German catalog covers all of them and
that the catalogs are valid. It needs the gettext tools (`msgfmt`, `xgettext`,
`msgcmp`).

# Distro Customization

Setup tries to customize itself based on the distro and environment available
around it, including in the following ways.

## `os-release` metadata

Setup uses the distro's name and logo extensively, so define those there.

Setup will also use `os-release` to determine if the distro is pre-release or
experimental software, and warn the user accordingly.

## EULA

Place an AppStream component at `$DATADIR/gnome-setup/eula.xml` with an
`agreement` of `type="eula"`. Setup will pick this file up and display the
EULA Agreement page. See `build-aux/demo-eula.xml` for an example EULA file.

The exact location of the EULA file, and the file format, are subject to change
between major GNOME releases, so make sure to test that the installer continues
to present everything correctly whenever you upgrade.

Please open issues if you need:

- more flexible formatting / layout
- multiple agreements
- optional agreements
- something else
