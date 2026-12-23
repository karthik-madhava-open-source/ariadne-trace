# Security policy

## Supported versions

Ariadne Trace has no releases at this time. Security fixes go to `main`.

## Report a vulnerability

Do not open a public issue for a security problem. Report the problem privately through GitHub. On the **Security** tab of the repository, select **Report a vulnerability** ([direct link](https://github.com/karthik-madhava-open-source/ariadne-trace/security/advisories/new)).

Include this data in your report:

- The problem that you found
- The steps that cause the problem
- The effect that you think the problem can have

You should get a first reply in 7 days or less. When a fix is ready, we publish the advisory. The advisory gives credit to you, unless you tell us not to include your name.

## Scope

You host Ariadne Trace yourself. The most useful reports are about these parts:

- The collector (`ariadne-trace-collector`)
- Span ingest and decoding
- The static pass on agent source code
- The Python adapters

**Warning:** The collector has no authentication at this time. It listens on `127.0.0.1` by default. Do not connect it to a network that you do not trust.
