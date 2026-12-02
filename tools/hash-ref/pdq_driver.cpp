// Hash pixel buffers with Meta's PDQ C++ reference, for tools/hash-ref/capture_pdq_blockhash.py.
//
// Built against a ThreatExchange checkout; capture_pdq_blockhash.py names the commit and compiles
// it. Reads records from stdin and writes one line for each:
//
//   rgb W H\n  then W*H*3 bytes, row by row  -> "<hex> <quality>", through fillFloatLumaFromRGB
//   grey W H\n then W*H bytes                -> "<hex> <quality>", through fillFloatLumaFromGrey
//   luma W H\n then W*H little-endian floats -> "<hex> <quality>", from that luma as it is
//   table\n                                  -> the 16x64 DCT matrix as 1024 float bit patterns
//
// Every path is the one the reference's own hasher takes: luma, pdqHash256FromFloatLuma, and
// Hash256::format for the hex.

#include <pdq/cpp/common/pdqhashtypes.h>
#include <pdq/cpp/downscaling/downscaling.h>
#include <pdq/cpp/hashing/pdqhashing.h>

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <string>
#include <vector>

using namespace facebook::pdq;

static void hash_luma(std::vector<float>& luma, int width, int height) {
  std::vector<float> scratch(luma.size());
  static float buffer64x64[64][64];
  static float buffer16x64[16][64];
  static float buffer16x16[16][16];
  hashing::Hash256 hash;
  int quality = 0;
  hashing::pdqHash256FromFloatLuma(
      luma.data(), scratch.data(), height, width, buffer64x64, buffer16x64, buffer16x16, hash, quality);
  std::printf("%s %d\n", hash.format().c_str(), quality);
}

// The DCT matrix the reference computes, read back through its own dct64To16: the 64x64 input with
// a single 1 in column 0 at row k gives T[i][0] = D[i][k].
static void print_table() {
  static float a[64][64];
  static float t[16][64];
  static float b[16][16];
  std::vector<uint32_t> table(16 * 64);
  for (int k = 0; k < 64; k++) {
    std::memset(a, 0, sizeof a);
    a[k][0] = 1.0f;
    hashing::dct64To16(a, t, b);
    for (int i = 0; i < 16; i++) {
      uint32_t bits;
      std::memcpy(&bits, &t[i][0], sizeof bits);
      table[i * 64 + k] = bits;
    }
  }
  for (size_t i = 0; i < table.size(); i++) {
    std::printf("%08x%c", table[i], i + 1 == table.size() ? '\n' : ' ');
  }
}

int main() {
  std::string kind;
  while (std::cin >> kind) {
    if (kind == "table") {
      print_table();
      continue;
    }
    int width = 0, height = 0;
    std::cin >> width >> height;
    std::cin.get();
    size_t pixels = size_t(width) * size_t(height);
    std::vector<float> luma(pixels);
    if (kind == "rgb") {
      std::vector<uint8_t> rgb(pixels * 3);
      std::cin.read(reinterpret_cast<char*>(rgb.data()), rgb.size());
      downscaling::fillFloatLumaFromRGB(
          &rgb[0], &rgb[1], &rgb[2], height, width, width * 3, 3, luma.data());
    } else if (kind == "grey") {
      std::vector<uint8_t> grey(pixels);
      std::cin.read(reinterpret_cast<char*>(grey.data()), grey.size());
      downscaling::fillFloatLumaFromGrey(&grey[0], height, width, width, 1, luma.data());
    } else if (kind == "luma") {
      std::cin.read(reinterpret_cast<char*>(luma.data()), pixels * sizeof(float));
    } else {
      std::fprintf(stderr, "unknown record `%s`\n", kind.c_str());
      return 1;
    }
    hash_luma(luma, width, height);
    std::fflush(stdout);
  }
  return 0;
}
