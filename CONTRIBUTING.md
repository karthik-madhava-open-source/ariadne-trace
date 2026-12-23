# Contribute to Ariadne Trace

Thank you for your help. Ariadne Trace is free and open source under the [Apache License 2.0](LICENSE). This does not change: all persons can use all the content of `main` under that license.

## License of contributions

When you submit a contribution, you agree that its license is the Apache License 2.0. A contribution is a pull request, a patch or any other change. This is the same license as for the remaining parts of the project (refer to section 5 of the license). You keep the copyright to your work. There is no contributor license agreement (CLA). No person can put a contribution under more restrictive terms at a later time.

## Developer Certificate of Origin (DCO)

You must sign off each commit. The sign-off certifies that you wrote the commit, or that you have the right to submit it under the license of the project. The sign-off is a line at the end of the commit message:

```
Signed-off-by: Your Name <you@example.com>
```

Git adds the line when you use `-s`:

```sh
git commit -s -m "Explain what the change does"
```

Use your real name. Use an email address at which persons can speak to you. To sign off commits that are already on your branch:

```sh
git rebase --signoff main
git push --force-with-lease
```

When you add the sign-off, you certify the text that follows. The text is from <https://developercertificate.org/>:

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

We cannot merge a pull request if one of its commits does not have a sign-off.

## Make a change

1. Fork the repository and create a branch from `main`.
2. Write all backend code in Rust. Use Python and TypeScript only for agent-side adapters and reference agents.
3. Run the checks before you open a pull request. [docs/development.md](docs/development.md) gives the layout, the tests and the procedure to make the fixtures again:

   ```sh
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   (cd adapters/langgraph && uv run pytest -q)
   scripts/e2e.sh
   ```

4. Open a pull request against `main`. Tell the reviewers what the change does and why it is necessary.
