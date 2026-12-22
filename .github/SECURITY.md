# Security

## Reporting a problem

Please don't open a public issue. Report it privately instead: on the
[Security tab](https://github.com/curlily/Attune/security), choose
**Report a vulnerability**. Only the maintainer sees it.

Say what someone could do with it, how to reproduce it, and which version you
used. If you attach a saved log, know that it holds song titles, names and the
join code.

Attune is a hobby project by one person, so a reply can take some days. Fixes go
into the next release, and you're credited unless you'd rather not be.

## Versions

Only the [latest release](https://github.com/curlily/Attune/releases/latest) gets
fixes. Installed copies offer it themselves.

## What counts

The desktop app, the relay, the download page and the way releases are built and
signed. For example:

- taking someone's place in a session, or reading one without its code
- making Attune run code or open something through a session, a link or an update
- crashing the relay, or getting around its limits

Please test against [a relay of your own](https://github.com/curlily/Attune#run-your-own-relay), not the
public one: people are listening there.

## Known and accepted

- **Anyone with a join code can join.** Codes are four letters, and failed attempts
  are limited per address.
- **Programs on your own computer can use a music app's debug port** while Attune is
  connected to it. That's how Attune controls the app; see
  [Privacy and security](https://github.com/curlily/Attune#privacy-and-security).
- **The installer has no Windows certificate**, so Windows warns about it. Updates
  are signed with Attune's own key.
