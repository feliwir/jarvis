// What every shader starts with: its parameters, up to 16 words of push
// constants (read with pu and pf), and helpers.

layout(push_constant) uniform Params {
    uint p[16];
} params;

#define pu(i) params.p[i]
#define pf(i) uintBitsToFloat(params.p[i])

// The workgroup's index in a line of them, folded into two dimensions by
// the dispatch (one holds at most 65535).
uint linear_group() {
    return gl_WorkGroupID.x + gl_WorkGroupID.y * gl_NumWorkGroups.x;
}

uint byte_of(uint word, uint b) {
    return (word >> (b * 8u)) & 0xffu;
}

float i8f(uint b) {
    return float(int(b << 24) >> 24);
}

// Threads of the kernels that work element by element.
#define LINEAR_THREADS 256u
