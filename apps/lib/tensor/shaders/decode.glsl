// The weight formats, chosen by FORMAT_<name>: GGUF's blocks as the GPU
// keeps them (padded to whole words; Q4_0's and Q8_0's scale after their
// values), read from the words `w`, which the kernel declares first.
//
//   float elem(uint rb, uint c): element c of the row whose words start
//   at rb.
//   UNIT_LOOP(rb, u): the 32 elements of unit u of that row (elements
//   32u .. 32u + 32), each given to EMIT(i, v), which the kernel defines:
//   element i (0..32) has value v.

uint wbyte(uint at, uint byte) {
    return byte_of(w[at + byte / 4u], byte % 4u);
}

#if defined(FORMAT_Q4K) || defined(FORMAT_Q5K)
// The scale and minimum of group j of the block at b (llama.cpp's
// get_scale_min_k4); its 12 bytes start at byte 4.
vec2 scale_min(uint b, uint j) {
    if (j < 4u) {
        return vec2(float(wbyte(b, 4u + j) & 63u), float(wbyte(b, 8u + j) & 63u));
    }
    uint sc = (wbyte(b, 8u + j) & 0x0fu) | ((wbyte(b, j) >> 6u) << 4u);
    uint m = (wbyte(b, 8u + j) >> 4u) | ((wbyte(b, 4u + j) >> 6u) << 4u);
    return vec2(float(sc), float(m));
}
#endif

#if defined(FORMAT_F32)

float elem(uint rb, uint c) {
    return uintBitsToFloat(w[rb + c]);
}
#define UNIT_LOOP(rb, u) \
    for (uint i_ = 0u; i_ < 32u; i_++) { \
        EMIT(i_, uintBitsToFloat(w[(rb) + (u) * 32u + i_])); \
    }

#elif defined(FORMAT_F16)

float elem(uint rb, uint c) {
    return unpackHalf2x16(w[rb + c / 2u])[c % 2u];
}
#define UNIT_LOOP(rb, u) \
    for (uint t_ = 0u; t_ < 16u; t_++) { \
        vec2 h_ = unpackHalf2x16(w[(rb) + (u) * 16u + t_]); \
        EMIT(2u * t_, h_.x); \
        EMIT(2u * t_ + 1u, h_.y); \
    }

#elif defined(FORMAT_BF16)

float elem(uint rb, uint c) {
    uint word = w[rb + c / 2u];
    return uintBitsToFloat(((word >> ((c % 2u) * 16u)) & 0xffffu) << 16u);
}
#define UNIT_LOOP(rb, u) \
    for (uint t_ = 0u; t_ < 16u; t_++) { \
        uint word_ = w[(rb) + (u) * 16u + t_]; \
        EMIT(2u * t_, uintBitsToFloat(word_ << 16u)); \
        EMIT(2u * t_ + 1u, uintBitsToFloat(word_ & 0xffff0000u)); \
    }

#elif defined(FORMAT_Q4_0)

// Values in words 0..4, the scale in word 4.
float elem(uint rb, uint c) {
    uint b = rb + (c / 32u) * 5u;
    uint i = c % 32u;
    float d = unpackHalf2x16(w[b + 4u]).x;
    uint byte = wbyte(b, i % 16u);
    uint nib = i >= 16u ? byte >> 4u : byte & 0x0fu;
    return (float(nib) - 8.0) * d;
}
#define UNIT_LOOP(rb, u) { \
    uint b_ = (rb) + (u) * 5u; \
    float d_ = unpackHalf2x16(w[b_ + 4u]).x; \
    for (uint t_ = 0u; t_ < 4u; t_++) { \
        uint word_ = w[b_ + t_]; \
        for (uint k_ = 0u; k_ < 4u; k_++) { \
            uint byte_ = byte_of(word_, k_); \
            EMIT(4u * t_ + k_, (float(byte_ & 0x0fu) - 8.0) * d_); \
            EMIT(16u + 4u * t_ + k_, (float(byte_ >> 4u) - 8.0) * d_); \
        } \
    } }

#elif defined(FORMAT_Q8_0)

// Values in words 0..8, the scale in word 8.
float elem(uint rb, uint c) {
    uint b = rb + (c / 32u) * 9u;
    return i8f(wbyte(b, c % 32u)) * unpackHalf2x16(w[b + 8u]).x;
}
#define UNIT_LOOP(rb, u) { \
    uint b_ = (rb) + (u) * 9u; \
    float d_ = unpackHalf2x16(w[b_ + 8u]).x; \
    for (uint t_ = 0u; t_ < 8u; t_++) { \
        uint word_ = w[b_ + t_]; \
        for (uint k_ = 0u; k_ < 4u; k_++) { \
            EMIT(4u * t_ + k_, i8f(byte_of(word_, k_)) * d_); \
        } \
    } }

#elif defined(FORMAT_Q4K)

float elem(uint rb, uint c) {
    uint b = rb + (c / 256u) * 36u;
    uint i = c % 256u;
    uint chunk = i / 64u;
    uint l = i % 64u;
    vec2 dm = unpackHalf2x16(w[b]);
    vec2 sm = scale_min(b, 2u * chunk + l / 32u);
    uint byte = wbyte(b, 16u + 32u * chunk + l % 32u);
    uint nib = l >= 32u ? byte >> 4u : byte & 0x0fu;
    return dm.x * sm.x * float(nib) - dm.y * sm.y;
}
#define UNIT_LOOP(rb, u) { \
    uint b_ = (rb) + ((u) / 8u) * 36u; \
    uint j_ = (u) % 8u; \
    vec2 dm_ = unpackHalf2x16(w[b_]); \
    vec2 sm_ = scale_min(b_, j_); \
    float d1_ = dm_.x * sm_.x; \
    float m1_ = dm_.y * sm_.y; \
    uint at_ = b_ + 4u + 8u * (j_ / 2u); \
    for (uint t_ = 0u; t_ < 8u; t_++) { \
        uint q_ = (w[at_ + t_] >> (4u * (j_ % 2u))) & 0x0f0f0f0fu; \
        for (uint k_ = 0u; k_ < 4u; k_++) { \
            EMIT(4u * t_ + k_, d1_ * float(byte_of(q_, k_)) - m1_); \
        } \
    } }

#elif defined(FORMAT_Q5K)

float elem(uint rb, uint c) {
    uint b = rb + (c / 256u) * 44u;
    uint i = c % 256u;
    uint chunk = i / 64u;
    uint l = i % 64u;
    uint hi = l / 32u;
    uint ll = l % 32u;
    vec2 dm = unpackHalf2x16(w[b]);
    vec2 sm = scale_min(b, 2u * chunk + hi);
    uint nib = (wbyte(b, 48u + 32u * chunk + ll) >> (4u * hi)) & 0x0fu;
    uint h = (wbyte(b, 16u + ll) >> (2u * chunk + hi)) & 1u;
    return dm.x * sm.x * float(nib + 16u * h) - dm.y * sm.y;
}
#define UNIT_LOOP(rb, u) { \
    uint b_ = (rb) + ((u) / 8u) * 44u; \
    uint j_ = (u) % 8u; \
    uint chunk_ = j_ / 2u; \
    uint hi_ = j_ % 2u; \
    vec2 dm_ = unpackHalf2x16(w[b_]); \
    vec2 sm_ = scale_min(b_, j_); \
    float d1_ = dm_.x * sm_.x; \
    float m1_ = dm_.y * sm_.y; \
    for (uint t_ = 0u; t_ < 8u; t_++) { \
        uint q_ = (w[b_ + 12u + 8u * chunk_ + t_] >> (4u * hi_)) & 0x0f0f0f0fu; \
        uint h_ = (w[b_ + 4u + t_] >> (2u * chunk_ + hi_)) & 0x01010101u; \
        for (uint k_ = 0u; k_ < 4u; k_++) { \
            EMIT(4u * t_ + k_, d1_ * float(byte_of(q_, k_) + 16u * byte_of(h_, k_)) - m1_); \
        } \
    } }

#elif defined(FORMAT_Q6K)

float elem(uint rb, uint c) {
    uint b = rb + (c / 256u) * 53u;
    uint i = c % 256u;
    uint half_ = i / 128u;
    uint r = i % 128u;
    uint q = r / 32u;
    uint l = r % 32u;
    uint qlb = wbyte(b, 64u * half_ + l + (q & 1u) * 32u);
    uint low = q >= 2u ? qlb >> 4u : qlb & 0x0fu;
    uint hi2 = (wbyte(b, 128u + 32u * half_ + l) >> (2u * q)) & 3u;
    float sc = i8f(wbyte(b, 192u + 8u * half_ + l / 16u + 2u * q));
    float d = unpackHalf2x16(w[b + 52u]).x;
    return d * sc * (float(low | (hi2 << 4u)) - 32.0);
}
#define UNIT_LOOP(rb, u) { \
    uint b_ = (rb) + ((u) / 8u) * 53u; \
    uint j_ = (u) % 8u; \
    uint half_ = j_ / 4u; \
    uint q_ = j_ % 4u; \
    float d_ = unpackHalf2x16(w[b_ + 52u]).x; \
    float s0_ = d_ * i8f(wbyte(b_, 192u + 8u * half_ + 2u * q_)); \
    float s1_ = d_ * i8f(wbyte(b_, 193u + 8u * half_ + 2u * q_)); \
    uint ql_ = b_ + 16u * half_ + 8u * (q_ & 1u); \
    uint qh_ = b_ + 32u + 8u * half_; \
    for (uint t_ = 0u; t_ < 8u; t_++) { \
        uint lw_ = (w[ql_ + t_] >> (4u * (q_ / 2u))) & 0x0f0f0f0fu; \
        uint hw_ = (w[qh_ + t_] >> (2u * q_)) & 0x03030303u; \
        float sc_ = t_ >= 4u ? s1_ : s0_; \
        for (uint k_ = 0u; k_ < 4u; k_++) { \
            EMIT(4u * t_ + k_, sc_ * (float(byte_of(lw_, k_) | (byte_of(hw_, k_) << 4u)) - 32.0)); \
        } \
    } }

#else
#error "no FORMAT_ defined"
#endif
