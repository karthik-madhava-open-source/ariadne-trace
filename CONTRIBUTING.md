# Contributing to Ariadne Trace

Thanks for helping. Ariadne Trace is free and open source under the [Apache License 2.0](LICENSE), and it stays that way: everything merged into `main` is available to everyone under that license.

## License of contributions

By submitting a contribution (a pull request, patch or any other change), you agree that it is licensed under the Apache License 2.0, the same license as the rest of the project (see section 5 of the license). You keep the copyright to your work. There is no contributor license agreement (CLA), and no contribution can later be relicensed under more restrictive terms.

## Developer Certificate of Origin (DCO)

Every commit must be signed off to certify that you wrote it or otherwise have the right to submit it under the project's license. The sign-off is a line at the end of the commit message:

```
Signed-off-by: Your Name <you@example.com>
```

Git adds it for you with `-s`:

```sh
git commit -s -m "Explain what the change does"
```

Use your real name and an email address you can be reached at. To sign off commits you already made on your branch:

```sh
git rebase --signoff main
git push --force-with-lease
```

By adding the sign-off you certify the following, from <https://developercertificate.org/>:

```
Developer Certificate of Origin
Version 1.1

Copyright (C) 2004, 2006 The Linux Foundation and its contributors.

Everyone is permitted to copy and distribute verbatim copies of this
license document, but changing it is not allowed.


Developer's Certificate of Origin 1.1

By making a contribution to this project, I certify that:

(a) The contribution was created in whole or in part by me and I
    have the right to submit it under the open source license
    indicated in the file; or

(b) The contribution is based upon previous work that, to the best
    of my knowledge, is covered under an appropriate open source
    license and I have the right under that license to submit that
    work with modifications, whether created in whole or in part
    by me, under the same open source license (unless I am
    permitted to submit under a different license), as indicated
    in the file; or

(c) The contribution was provided directly to me by some other
    person who certified (a), (b) or (c) and I have not modified
    it.

(d) I understand and agree that this project and the contribution
    are public and that a record of the contribution (including all
    personal information I submit with it, including my sign-off) is
    maintained indefinitely and may be redistributed consistent with
    this project or the open source license(s) involved.
```

Pull requests with commits that are not signed off can't be merged.

## Making a change

1. Fork the repository and create a branch from `main`.
2. Keep backend code in Rust. Python and TypeScript are used only for agent-side adapters and reference agents.
3. Run the checks before you open a pull request. [docs/development.md](docs/development.md) explains the layout, the tests and how to regenerate fixtures:

   ```sh
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   (cd adapters/langgraph && uv run pytest -q)
   scripts/e2e.sh
   ```

4. Open a pull request against `main` that explains what the change does and why.
