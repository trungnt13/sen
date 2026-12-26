#include <immintrin.h>
#include <stdio.h>
#include <stdlib.h>

enum { B = 32, TILE = B * B };

static inline void store_mx(float *p, __m256 a, __m256 b, __m256 c, __m256 d) {
    const __m256 sign = _mm256_set1_ps(-0.0f);
    __m256 m = _mm256_max_ps(
        _mm256_max_ps(_mm256_andnot_ps(sign, a), _mm256_andnot_ps(sign, b)),
        _mm256_max_ps(_mm256_andnot_ps(sign, c), _mm256_andnot_ps(sign, d)));
    __m128 h = _mm_max_ps(_mm256_castps256_ps128(m), _mm256_extractf128_ps(m, 1));
    h = _mm_max_ps(h, _mm_movehl_ps(h, h));
    h = _mm_max_ss(h, _mm_shuffle_ps(h, h, 1));
    int exp = (_mm_cvtsi128_si32(_mm_castps_si128(h)) >> 23) - 142;
    if (exp < -127) exp = -127;
    const __m256 encode = _mm256_castsi256_ps(_mm256_set1_epi32((127 - exp) << 23));
    const __m256 decode = _mm256_castsi256_ps(
        _mm256_set1_epi32(exp == -127 ? 0x00400000 : (127 + exp) << 23));
    const __m256 lo = _mm256_set1_ps(-65504.0f), hi = _mm256_set1_ps(65504.0f);
#define ROUND(x) _mm256_mul_ps(decode, _mm256_cvtph_ps(_mm256_cvtps_ph( \
    _mm256_min_ps(hi, _mm256_max_ps(lo, _mm256_mul_ps(x, encode))), \
    _MM_FROUND_TO_NEAREST_INT)))
    _mm256_store_ps(p, ROUND(a));
    _mm256_store_ps(p+8, ROUND(b));
    _mm256_store_ps(p+16, ROUND(c));
    _mm256_store_ps(p+24, ROUND(d));
#undef ROUND
}

static inline void round_copy(float *dst, const float *src) {
    store_mx(dst, _mm256_load_ps(src), _mm256_load_ps(src+8),
             _mm256_load_ps(src+16), _mm256_load_ps(src+24));
}

static int invert_tile(float *a) {
    // In-place Gauss-Jordan sweep. The pivot column is replaced with the
    // reciprocal-weighted coefficients rather than discarded.
    for (int k = 0; k < B; ++k) {
        float *p = a + k*B;
        if (p[k] == 0.0f) return 1;
        const float recip = 1.0f / p[k];
        const __m256 r = _mm256_set1_ps(-recip);
        for (int j = 0; j < B; j += 8)
            _mm256_store_ps(p+j, _mm256_mul_ps(_mm256_load_ps(p+j), r));
        p[k] = 0.0f;
        for (int i = 0; i < B; ++i) {
            if (i == k) continue;
            float *row = a + i*B;
            const float coefficient = row[k];
            const __m256 v = _mm256_set1_ps(coefficient);
            for (int j = 0; j < B; j += 8)
                _mm256_store_ps(row+j, _mm256_fmadd_ps(v, _mm256_load_ps(p+j), _mm256_load_ps(row+j)));
            row[k] = coefficient * recip;
        }
        p[k] = recip;
    }
    for (int i = 0; i < B; ++i) round_copy(a+i*B, a+i*B);
    return 0;
}

static inline void update(float *out, const float *left, const float *right, int add) {
    for (int i = 0; i < B; i += 2) {
        float *x = out + i*B, *y = x+B;
#define LOAD(p) (add ? _mm256_load_ps(p) : _mm256_setzero_ps())
        __m256 x0 = LOAD(x), x1 = LOAD(x+8), x2 = LOAD(x+16), x3 = LOAD(x+24);
        __m256 y0 = LOAD(y), y1 = LOAD(y+8), y2 = LOAD(y+16), y3 = LOAD(y+24);
#undef LOAD
#pragma GCC unroll 4
        for (int k = 0; k < B; ++k) {
            const __m256 a = _mm256_broadcast_ss(left+i*B+k);
            const __m256 b = _mm256_broadcast_ss(left+(i+1)*B+k);
            const float *r = right + k*B;
#define STEP(idx) do { \
    const __m256 p = _mm256_load_ps(r + 8*(idx)); \
    x##idx = _mm256_fmadd_ps(a, p, x##idx); \
    y##idx = _mm256_fmadd_ps(b, p, y##idx); \
} while (0)
            STEP(0); STEP(1); STEP(2); STEP(3);
#undef STEP
        }
        store_mx(x, x0, x1, x2, x3);
        store_mx(y, y0, y1, y2, y3);
    }
}

static void multiply(float *dst, size_t ds, const float *left, size_t ls,
                     const float *right, size_t rs, int n, int add) {
    for (int i = 0; i < n; ++i)
        for (int j = 0; j < n; ++j) {
            float *out = dst + (i*ds+j)*TILE;
            const float *l = left + i*ls*TILE, *r = right + j*TILE;
            update(out, l, r, add);
            for (int k = 1; k < n; ++k)
                update(out, l+k*TILE, r+k*rs*TILE, 1);
        }
}

static int invert(float *r, size_t stride, int n, float *work) {
    if (n == 1) return invert_tile(r);
    const int m = n/2;
    const size_t elements = (size_t)m*m*TILE;
    float *u = r + m*TILE, *l = r + m*stride*TILE, *s = l + m*TILE;
    float *b = work, *c = b + elements;
    // Invert R, then S + B*U, where B=-L*inv(R), C=-inv(R)*U.
    // Tile products use FP32 within each K=32 term and round on every store.
    if (invert(r, stride, m, work)) return 1;
    multiply(b, m, l, stride, r, stride, m, 0);
    multiply(c, m, r, stride, u, stride, m, 0);
    for (size_t i = 0; i < 2*elements; ++i) work[i] = -work[i];
    multiply(s, stride, b, m, u, stride, m, 1);
    if (invert(s, stride, m, c+elements)) return 1;
    multiply(l, stride, s, stride, b, m, m, 0);
    multiply(u, stride, c, m, s, stride, m, 0);
    multiply(r, stride, c, m, l, stride, m, 1);
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    const int n = atoi(argv[1]);
    if (n != 256 && n != 512 && n != 1024) return 2;
    const int blocks = n/B;
    const size_t count = (size_t)n*n;
    float *matrix = aligned_alloc(64, count*sizeof(float));
    float *work = aligned_alloc(64, count*sizeof(float));
    if (!matrix || !work) return 1;
    FILE *f = fopen("input.bin", "rb");
    if (!f || fread(work, sizeof(float), count, f) != count) return 1;
    fclose(f);
    for (int i = 0; i < n; ++i)
        for (int j = 0; j < blocks; ++j)
            round_copy(matrix + ((i/B)*blocks+j)*TILE+(i%B)*B, work+i*n+j*B);
    if (invert(matrix, blocks, blocks, work)) return 1;
    for (int i = 0; i < n; ++i)
        for (int j = 0; j < blocks; ++j)
            for (int k = 0; k < B; ++k)
                work[i*n+j*B+k] = matrix[((i/B)*blocks+j)*TILE+(i%B)*B+k];
    f = fopen("output.bin", "wb");
    if (!f || fwrite(work, sizeof(float), count, f) != count) return 1;
    const int status = fclose(f);
    free(matrix);
    free(work);
    return status != 0;
}
