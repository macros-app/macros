# Contributing to Macros

Thanks for your interest in contributing to Macros! This document explains the
licensing terms that apply to every contribution.

## Licensing of Contributions

Macros is licensed under the [MIT License](LICENSE). To keep the project freely
usable and legally unambiguous, **all contributions must be made available under
the same MIT License.**

By submitting a contribution to this project (for example, by opening a pull
request, sending a patch, or otherwise providing code, documentation, or other
material), you agree that:

1. **You license your contribution under the MIT License.** Your contribution,
   and any derivative works of it, are provided under the terms of the MIT
   License found in the [`LICENSE`](LICENSE) file, and you grant all recipients
   the rights described therein.

2. **You have the right to license it.** The contribution is your original work,
   or you otherwise have the necessary rights to submit it under the MIT License.
   If your employer has rights to work you create, you have received permission
   to make the contribution on their behalf, or your employer has waived such
   rights.

3. **You certify the Developer Certificate of Origin.** Your contribution
   complies with the [Developer Certificate of Origin](https://developercertificate.org/)
   (reproduced below).

If you cannot agree to these terms, please do not submit a contribution.

## Developer Certificate of Origin

To certify the above, add a `Signed-off-by` line to your commit messages:

```
Signed-off-by: Your Name <your.email@example.com>
```

Git can add this automatically with the `-s` flag:

```
git commit -s -m "Your commit message"
```

The full text of the Developer Certificate of Origin, version 1.1:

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

## Third-Party Code

If your contribution includes code you did not write (for example, a vendored
library or a snippet from another project), it must be compatible with the MIT
License, and you must clearly attribute it and note its license. Add the
relevant license information to [`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md).

## Running a Development Build

By default, a running Macros instance starts an edit server and new `macros`
launches (including `cargo run`) hand off to it instead of starting a second
GUI process. To run a local build alongside an already-open Macros window,
set `MACROS_NO_HANDOFF=1` or pass `--new-window` (`-N` / `--standalone`):

```sh
MACROS_NO_HANDOFF=1 cargo run
# or
cargo run -- --new-window
```
