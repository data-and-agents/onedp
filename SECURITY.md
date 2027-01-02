# Report a vulnerability

On GitHub, open the repository's **Security** tab. If **Report a vulnerability**
is available, use it to send a private report. Otherwise, contact a maintainer
privately. Keep vulnerability details out of public issues and pull requests.

Include the onedp version or Git revision, the operating system, the impact,
and steps to reproduce the issue with synthetic data. Remove credentials and
sensitive data from attachments and command output.

## Handle local data

Keep snapshot databases, restores, and graph output private when they contain
sensitive data. Keep secrets outside the pipeline directory. Review
`onedp preview` privately before saving. It displays names and sizes.
Config rules and `.onedpignore` can override Git exclusions. In 0.4.0,
even explicitly selected likely secrets require `--allow-secret` on the
saving command. That option covers every selected match, including both
captures of a run. Filename checks can miss credentials. History retains
previously saved bytes even after an exclusion is added.

Review the command in `onedp.json` before running `onedp run`. The command runs
with your permissions and can access files outside the pipeline.
