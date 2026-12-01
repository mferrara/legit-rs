# Contributing

## Reporting a bug

Open an issue. A good report holds:

- the crate and its version, and your Rust version (`rustc --version`);
- the smallest code or input that shows the problem;
- what you expected, and what happened instead, with the full error or panic message;
- for a hash that changed or differs from another implementation: the input file or text, the
  hash definition you used, and both values.

One problem per issue makes it easier to track and to close.

## Pull requests

This repository is published from a private working repository, one commit per release. A pull
request is welcome and will be read, but it is not merged here: if the change is taken, it is
applied upstream and arrives with the next release, and the pull request is closed with a note
saying so. For anything larger than a small fix, open an issue first to agree the approach.

A change must pass the three commands in the [README](README.md#development).

## Security

Do not open a public issue for a security problem. Report it privately with GitHub's private
vulnerability reporting: the **Report a vulnerability** button under this repository's
**Security** tab.
