# Third-party assets

`potion-base-8M.i8.bin` is derived (int8 quantization, format ADR-0005) from the Model2Vec model
`minishlab/potion-base-8M` (https://huggingface.co/minishlab/potion-base-8M), license **MIT**
(verified on the Hugging Face API on 2026-12-09). Copyright (c) the MinishLab authors.
The MIT license text applies to this file: permission is granted, free of charge, to use, copy,
modify, merge, publish, distribute, sublicense, and/or sell copies, provided the copyright notice
and permission notice are included; the software is provided "as is", without warranty of any kind.

`potion-multilingual.i8.bin` is derived (vocabulary pruned to 60 000 Latin-script pieces, int8
quantization, `tools/prune_multilingual.py`, ADR-0019) from the Model2Vec model
`minishlab/potion-multilingual-128M` (https://huggingface.co/minishlab/potion-multilingual-128M),
license **MIT** (verified on the Hugging Face API on 2026-12-11). Copyright (c) the MinishLab authors.
Its tokenizer vocabulary comes from `BAAI/bge-m3` (MIT). The MIT terms above apply to this file too.
