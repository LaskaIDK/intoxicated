# Support

## Report a bug, ask for a feature, or write down a finding

[Open an issue](https://github.com/luohoa97/cordial/issues/new/choose) and
pick the template that matches. Every one of them asks for the same
**Diagnostics** block — get it from **Settings → Report a Problem** in
Cordial, or run `cordial --diagnostics` (`cordial-shell --diagnostics` from a
checkout). It carries the Cordial and Roblox build, your kernel and
distribution, and how Cordial was installed — no account, no token, no
profile name, and nothing from your home directory. It is shown on screen
before it is copied, so read it before you paste it.

Five templates, routed by shape:

| Template | Use it when |
|---|---|
| **Bug report** | Something behaves differently from what you expected |
| **A Roblox feature does not work** | Something Android would answer that Cordial silently does nothing for |
| **Roblox updated and something broke** | A new Roblox build fails to load, or reaches for a symbol Cordial does not have |
| **Feature or capability** | Something Cordial, or a plugin, should be able to do |
| **Finding** | Something you established about the engine, including something that turned out to be wrong |

There is no blank-issue option — a report without the shape one of these
gives it is much harder to act on, and the templates exist so nobody has to
guess what to include.

## Get help, or just talk to us

For getting Cordial running, quick questions, and what is currently being
worked on, [the Discord](https://discord.gg/qJzU3Xfr9b) is faster than an
issue and does not need a template. Bugs and feature requests found there
still belong in an issue afterwards — chat is not searchable and does not
get triaged, so something reported only there is easy to lose.

## Security issue

Report it privately through [a GitHub security
advisory](https://github.com/luohoa97/cordial/security/advisories/new)
rather than in a public issue.

## Before you file anything

[`docs/NEXT.md`](../docs/NEXT.md) says what already works, what is blocking,
and what has already been ruled out — including a fair number of things that
looked like bugs and were not. It is worth a look before writing a report
from scratch.
