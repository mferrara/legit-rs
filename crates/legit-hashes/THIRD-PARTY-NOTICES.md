# Third-party notices

`legit-hashes` is MIT licensed (see `LICENSE.md`). Four of its definitions are ports of
third-party code, or hold constants taken from it, whose notices follow.

## PDQ

`src/pdq.rs` ports the hashing, downscaling and median code of Meta's PDQ C++ reference,
`pdq/cpp` in [ThreatExchange](https://github.com/facebook/ThreatExchange), at commit
`4af74a5ef94ff58b5744379a017b1f44be18bd3a`, and holds the DCT matrix that code computes. That code
is distributed under the following licence. Its median, `torben.cpp`, is marked as public domain:
the algorithm is Torben Mogensen's, the implementation N. Devillard's.

```text
BSD License

For ThreatExchange software

Copyright (c) Meta Platforms, Inc. and affiliates.

Redistribution and use in source and binary forms, with or without modification,
are permitted provided that the following conditions are met:

 * Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

 * Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

 * Neither the name Facebook nor the names of its contributors may be used to
   endorse or promote products derived from this software without specific
   prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## blockhash

`src/blockhash.rs` follows the "precise" method of
[blockhash](https://github.com/commonsmachinery/blockhash) and its Python port,
[blockhash-python](https://github.com/commonsmachinery/blockhash-python), at commit
`f28b741a1f6bfff25763ae42dc2190051079998c`: how each pixel is shared between blocks, and how each
band is thresholded. Both are distributed under the following licence.

```text
The MIT License (MIT)

Copyright (c) 2014 Commons Machinery

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## datasketch

`src/minhash.rs` and `src/minhash_legacy.rs` follow the MinHash of the Python library
[datasketch](https://github.com/ekzhu/datasketch), version 2.0.0, under its two 32-bit permutation
schemes: `src/minhash.rs` its default, `affine32`, and `src/minhash_legacy.rs` its `legacy`
scheme. Each follows its feature hash, its pre-mix where there is one, its permutation arithmetic,
and its empty-set value, and holds the 128 permutation parameters datasketch draws for
`MinHash(num_perm=128, seed=1)` under that scheme, as a table generated from datasketch itself.
datasketch is distributed under the following licence.

```text
The MIT License (MIT)

Copyright (c) 2015 ekzhu

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

## The `gif` feature's dependencies

No code of these crates is copied into this one; they are dependencies that the `gif` feature
adds to a build, each under its own licence, listed here so a distributor knows what the feature
brings in. With `image` 0.25.10 they are, as `Cargo.lock` pins them:

| Crate | Version | Licence | Role |
|---|---|---|---|
| [`gif`](https://github.com/image-rs/image-gif) | 0.14.2 | MIT or Apache-2.0 | The GIF decoder `image` uses |
| [`weezl`](https://github.com/image-rs/weezl) | 0.1.12 | MIT or Apache-2.0 | Its LZW decoder |
| [`color_quant`](https://github.com/image-rs/color_quant) | 1.1.0 | MIT | Colour quantisation for `image`'s GIF encoder, which `image`'s `gif` feature turns on with the decoder; this crate doesn't encode |

All three are pure Rust and compile no C.
