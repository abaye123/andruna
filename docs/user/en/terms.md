# Terms

[עברית](../he/terms.md) | [User guide](README.md)

The installer shows these terms before Andruna is installed. Andruna is
free software under the GNU Affero General Public License, version 3; the
terms below describe what Andruna sends, not your rights to the software.

**Automatic reports about the "installed from Google Play" setting.**
When you turn the "Set as installed from Google Play" setting on or off
for an app, or Andruna suggests it and you try it, Andruna automatically
sends a short report to Andruna's report service. The report contains
only: the app's package name, its version code, the fingerprint
(SHA-256) of the app's signing certificate, the Andruna version, how the
setting was changed (from the suggestion or by hand), which signs of an
install-source check Andruna saw, and whether the app then got past the
check. It contains no name, account, device identifier, log or content
from the app. The report service publishes the reports, grouped per app
and version, as a public issue on GitHub. The service sees your internet
address and uses it only to limit how many reports one network sends;
it does not store it with the report. These reports are part of using
Andruna and cannot be turned off; if you do not want them, do not use
this setting.

**Google services through microG, on by default.**
Andruna installs microG, free software that stands in for Google's
services, and runs it for your apps by default, with or without a Google
account. Even without an account, microG sends to Google: a device
check-in that registers this PC with Google, when microG runs and its last
check-in is old and again from time to time while it runs (it contains the
PC's manufacturer and model, Andruna's device and build names and version,
a description of the device such as its screen and Android features, your
language and time zone, random numbers microG makes up, and Andruna's own
random device serial, never a hardware serial); and, only when an app asks
for push messages, a registration of that app (its package name and
certificate fingerprint) followed by a connection to Google kept open to
receive the messages. Google sees your internet address. Andruna itself
sends nothing to Google. You can turn microG off at any time in the
Andruna app, on the Google page, by choosing No Google services; this
stops all of the above. If you sign in with a Google account, microG also
uses it for the apps that ask.

See also [Privacy](privacy.md).

<!-- Sources: the clause is the maintainer's text of 2026-12-05
(docs/decisions/0174-installer-of-record-set-by-the-user.md); the same
text is in installer/lang/en-US.nsh. The microG clause follows the
maintainer's decision of 2026-12-09 (ADR 0182); the same text is in
installer/lang/terms-en-US.txt. -->
