# BSRoformer.cpp in Karvus

BS-RoFormer / Mel-Band RoFormer inference on ggml, for stem separation: from
https://github.com/chenmozhijin/BSRoformer.cpp at commit
a7b9625f0f4146cacf3c46080d1139833cd4d4c2 (2026-06-16), MIT (`LICENSE`). Only the library's
sources are here; `tools/muscriptor` builds them (with `tools/separate`) with the ggml it already has.

Changes, marked `KARVUS`:

- the caller chooses the ggml backend (`BSRoformer::Initialize` takes it);
- messages go to stderr (stdout carries the helper's result);
- each stem's sums are freed as soon as it is finished, which saves about a third of the memory.
