// Independent decoder for the synthetic fixtures emitted by src/progressive.rs.
// No display server, RDP connection or H.264 decoder required.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <freerdp/codec/progressive.h>

#if FREERDP_MAJOR == 2
#define decode_frame progressive_decompress_ex
#else
#define decode_frame progressive_decompress
#endif

enum { WIDTH = 512, HEIGHT = 320, TILE = 64, SURFACE = 1 };
static BYTE pixels[HEIGHT][WIDTH][4], previous[HEIGHT][WIDTH][4];
static BYTE stream[sizeof(pixels)];

static void decode(PROGRESSIVE_CONTEXT* ctx, const char* path, UINT32 frame,
                   int left, int top, int right, int bottom)
{
    FILE* file = fopen(path, "rb");
    if (!file) {
        perror(path);
        exit(1);
    }
    const size_t bytes = fread(stream, 1, sizeof(stream), file);
    if (!bytes || ferror(file) || !feof(file)) {
        fprintf(stderr, "Invalid or oversized fixture %s\n", path);
        exit(1);
    }
    fclose(file);
    REGION16 damage;
    region16_init(&damage);
    memcpy(previous, pixels, sizeof(pixels));
    const INT32 rc = decode_frame(ctx, stream, (UINT32)bytes, &pixels[0][0][0],
                                  PIXEL_FORMAT_BGRA32, WIDTH * 4, 0, 0, &damage, SURFACE, frame);
    const RECTANGLE_16* r = region16_extents(&damage);
    if (rc < 0 || !r || r->left != left || r->top != top || r->right != right || r->bottom != bottom) {
        fprintf(stderr, "%s failed FreeRDP decode or damage check (rc=%d)\n", path, (int)rc);
        exit(1);
    }
    region16_uninit(&damage);
    for (int y = 0; y < HEIGHT; ++y) {
        for (int x = 0; x < WIDTH; ++x) {
            if ((x < left || x >= right || y < top || y >= bottom) &&
                memcmp(previous[y][x], pixels[y][x], 4)) {
                fprintf(stderr, "%s modified an unrelated pixel at %d,%d\n", path, x, y);
                exit(1);
            }
        }
    }
    printf("FreeRDP decoded %s (%zu bytes), damage [%d,%d)-[%d,%d)\n",
           path, bytes, left, top, right, bottom);
}

int main(void)
{
    PROGRESSIVE_CONTEXT* ctx = progressive_context_new(FALSE);
    if (!ctx || progressive_create_surface_context(ctx, SURFACE, WIDTH, HEIGHT) < 0) {
        fprintf(stderr, "Cannot create FreeRDP Progressive surface\n");
        return 1;
    }
    decode(ctx, "panel.rfx", 1, 0, 0, WIDTH, HEIGHT);
    // Wavelet quantization is lossy. Check every tile, so a blank region
    // cannot hide in a good average across the desktop.
    int error[HEIGHT / TILE][WIDTH / TILE] = {0};
    for (int y = 0; y < HEIGHT; ++y) {
        for (int x = 0; x < WIDTH; ++x) {
            const int ink = x >= 32 && x < 450 && y % 24 < 12 && x % 9 < 5;
            const int expected = ink ? 40 : 230 + y / 16;
            for (int c = 0; c < 3; ++c)
                error[y / TILE][x / TILE] += abs(pixels[y][x][c] - expected);
        }
    }
    int worst = 0;
    for (int row = 0; row < HEIGHT / TILE; ++row)
        for (int col = 0; col < WIDTH / TILE; ++col)
            if (error[row][col] > worst)
                worst = error[row][col];
    const double mae = worst / (3.0 * TILE * TILE);
    printf("Worst tile mean absolute channel error %.2f / 255\n", mae);
    if (mae > 12.0)
        return 1;

    decode(ctx, "caret.rfx", 2, 448, 0, 512, 64);
    for (int y = 24; y < 38; ++y) {
        for (int c = 0; c < 3; ++c) {
            if (previous[y][451][c] < 180 || pixels[y][451][c] > 60 || pixels[y][452][c] < 180) {
                fprintf(stderr, "Missing or blurred caret at y=%d\n", y);
                return 1;
            }
        }
    }
    decode(ctx, "swatch.rfx", 3, 0, 256, 64, 320);
    const int expected_bgr[] = {37, 112, 225};
    for (int y = 256; y < 320; ++y)
        for (int x = 0; x < 64; ++x)
            for (int c = 0; c < 3; ++c)
                if (abs(pixels[y][x][c] - expected_bgr[c]) > 5) {
                    fprintf(stderr, "Unexpected swatch pixel at %d,%d channel %d\n", x, y, c);
                    return 1;
                }
    progressive_context_free(ctx);
    return 0;
}
