# Governance

## Today

Open Model Link has **one maintainer**, [@mimshavandi](https://github.com/mimshavandi), who decides what goes into the specification. Decisions are made in public, in issues and pull requests in this repository.

The maintainer also builds Almend, the first host implementation. To keep the specification vendor-neutral:

- the specification contains no pricing, terms of service or other business terms of any implementation;
- a change that only one implementation needs is not a reason to change the specification;
- open questions ([spec/08-open-questions.md](spec/08-open-questions.md)) are decided in public, with the reasoning written down.

## Later

The stated intent is to move the specification to a **neutral foundation** once there are other implementers, so that no single vendor controls it. Until then, the maintainer will:

- invite people who maintain other implementations to review changes;
- add maintainers from other implementations when there are some;
- keep the licence Apache-2.0.

## Changes to the specification

1. Open an issue describing the problem.
2. Discuss options in the issue.
3. Send a pull request that changes the specification text, the schemas and the changelog together.

While the specification is a draft (0.x), breaking changes are allowed and are listed in [CHANGELOG.md](CHANGELOG.md).
