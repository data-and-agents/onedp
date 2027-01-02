# Contribute to onedp

For a bug report, include the onedp version, your operating system, and
commands that reproduce the problem with synthetic inputs. Describe the
expected and actual results. Report vulnerabilities privately through the
[security reporting process](SECURITY.md).

Describe the behavior and compatibility impact of your change in the pull
request. If you add dependencies, fixtures, examples, or third-party code,
record their sources and licenses and include the required notices. See
[source provenance and licensing](PROVENANCE.md).

## Check your change

Run these commands from the source directory using the
[build prerequisites](README.md#install-from-source) and Python 3.8+ for the synthetic replays.

```sh
cargo +stable fmt --check
cargo +stable test --locked -- --test-threads=1
```

For CLI changes, install the CLI and follow the
[snapshot walkthrough](README.md#read-the-evidence-and-recover-data).

## Sign off each commit

Read the [Developer Certificate of Origin 1.1](https://developercertificate.org/).
Sign off your own commit only if you can make that certification.

```sh
git commit -s
```

Git adds a `Signed-off-by` trailer using your configured name and email.
Use the same name and email in the sign-off and the commit author fields.
