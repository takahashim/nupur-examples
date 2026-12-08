# Nupur examples

Ruby extensions written on [Nupur](https://github.com/takahashim/nupur), the
Ruby binding layer for extensions in Rust. Each directory is an extension of
its own - its own Cargo workspace, Gemfile and Rakefile - built and tested
on its own:

| Example | What it shows |
| --- | --- |
| [`argon2/`](argon2) | Argon2id hashing: arguments and keywords checked, the GVL released for the work |
| [`json/`](json) | JSON parse and generate, held to the json gem 3.1.0: Hashes built in batches, the caller's `to_json`, a cancellable parse, documents shared between Ractors |

Neither is a gem to depend on. Each keeps, in `gaps.md`, what it found
missing in the layer while it was written.

## Building

Each example takes Nupur by path from a Nupur checkout beside this
repository (`../nupur`):

```bash
git clone https://github.com/takahashim/nupur ../nupur
cd argon2   # or json
bundle install
bundle exec rake spec
bundle exec rake symbols   # only Init_* and ruby_abi_version exported
```

CI builds both against Nupur's `main`, on every push and weekly, so a
change of the layer that breaks one is seen before a release.
