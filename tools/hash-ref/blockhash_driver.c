/* Hash RGBA buffers with the commonsmachinery/blockhash C reference, for
 * tools/hash-ref/capture_pdq_blockhash.py.
 *
 * The script copies the hashing functions of blockhash.c, everything before `process_image`
 * without the MagickWand include, to blockhash_functions.c beside this file and compiles both, so
 * no image library is needed. Reads records from stdin, each `W H\n` then W*H*4 bytes of RGBA row
 * by row, and writes for each the hex the reference's precise method, `blockhash`, gives at 16
 * bits a side.
 */

#include <stdio.h>
#include <stdlib.h>

#include "blockhash_functions.c"

int main(void)
{
    int width, height;
    while (scanf("%d %d", &width, &height) == 2) {
        unsigned char *data;
        int *hash;
        char *hex;

        getchar();
        data = malloc((size_t) width * height * 4);
        if (fread(data, 4, (size_t) width * height, stdin) != (size_t) width * height) {
            fprintf(stderr, "short record\n");
            return 1;
        }
        blockhash(16, data, width, height, &hash);
        hex = bits_to_hexhash(hash, 256);
        printf("%s\n", hex);
        fflush(stdout);
        free(hex);
        free(hash);
        free(data);
    }
    return 0;
}
