#!/bin/sh
# Release jobs generate the standalone phone-use installer with publisher identity and keys.
cat >&2 <<'HELP'
Download the phone-use install.sh from your publisher's signed GitHub Release.
On Linux, HarmonyOS NEXT USB access also needs packaging/70-phone-use-hdc.rules
installed in /etc/udev/rules.d/; reload udev rules and replug the phone.
For a source checkout, run: cargo install --path apps/phone-use --locked
HELP
exit 1
