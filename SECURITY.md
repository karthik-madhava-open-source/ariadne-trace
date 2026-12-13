# Security policy

## Supported versions

Ariadne Trace has no releases yet. Security fixes go to `main`.

## Reporting a vulnerability

Please do not open a public issue for a security problem. Report it privately through GitHub instead: on the repository's **Security** tab, choose **Report a vulnerability** ([direct link](https://github.com/karthik-madhava-open-source/ariadne-trace/security/advisories/new)).

Include what you found, how to reproduce it, and the impact you expect. You should get a first reply within 7 days. Once a fix is ready, the advisory is published with credit to you, unless you ask not to be named.

## Scope

Ariadne Trace is self-hosted. Reports are most useful when they concern the collector (`ariadne-trace-collector`), span ingest and decoding, the static pass over agent source code, or the Python adapters. The collector has no authentication yet and listens on `127.0.0.1` by default: do not expose it to an untrusted network.
