# Contributing to hex

You can help by describing what happened during a session, sharing a musical idea, correcting the manual or submitting a patch.

## Report a bug

[Search issues](https://github.com/fromvoid-audio/hex/issues?q=is%3Aissue) for the same problem. If you find it, add any new steps or details there. Otherwise, [open an issue](https://github.com/fromvoid-audio/hex/issues/new) with a title that names the action and the result.

For example, “Playback stops when I loop a WAV clip” gives someone a place to start. Include what you know.

- Which hex version or commit, operating system and computer did you use?
- What are the shortest steps that reproduce the problem? Does it happen every time?
- What did you expect to see or hear? What happened instead?
- For audio problems, which interface, sample rate, buffer size and plug-ins were involved?

GitHub issues are public. Check screenshots and logs for personal information and private paths. If a project helps reproduce the problem, make a small copy with sounds you can share. Keep your original safe.

## Suggest a workflow or improve the manual

Keep suggestions, code, tests, designs and documentation in Hex’s own terms.
Describe the musical goal, the action in Hex and the result you expect.
Keep outside product names, device comparisons and reference screenshots out
of submissions. Only dedicated design research comparing multiple third
parties may include credited examples, as described in the
[Hex identity rule](AGENTS.md#hard-rule-for-hex-identity).

For a [workflow suggestion](https://github.com/fromvoid-audio/hex/issues/new), describe a moment in a session. What were you making? What did you have to do? What would you like to be able to do while the music plays?

For a manual correction, include the chapter, the version you tried and the step that led you astray. You can also edit the [manual source](docs/manual/manual.md) directly in a pull request. The PDF and HTML guides share that source.

## Submit a pull request

1. For a substantial change, discuss the idea in an issue first so we can agree on the scope. A small documentation fix can go straight to a pull request.
2. Fork the repository and create a branch from the latest `main`. Follow the [build guide](docs/build.md) for your platform. If you're working on a Pulse ticket with an existing draft PR, use its assigned branch and PR.
3. Keep the change focused. Read the [engineering guidelines](AGENTS.md) and the source comments for the area you're changing. For a bug fix, reproduce the failure with a focused test and show that the fix makes it pass.
4. Review the diff and run the [checks for your change](docs/local-ci.md). For prose alone, check links, paths, examples and consistency with the documented behavior. No native build is needed for prose.
5. Open a pull request against `main`. Link the issue if there is one, explain the user-visible result and list the commands you ran, their results and anything still untested. For audio or interface changes, include short steps someone else can follow to hear or see the difference.

### Checking Rust changes

Start with the relevant test in the crate that owns the behavior. For example, to run the tuning broadcast library tests from the repository root:

```sh
cargo test --locked -p hex-mts --lib
```

Run the complete affected test suites and check the crates that use the changed code. Use `python3 scripts/local-ci.py --quick` for early feedback on formatting and repository rules. The [development workflow](docs/development-workflow.md) explains how to select and record the remaining checks before merge.

Keep manual listening and hands-on testing separate from automated results. A passing render test alone can't tell us whether playback was smooth on your audio interface.
