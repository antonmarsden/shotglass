// Video footage (#73, #215): one decoded frame's Y'CbCr planes → RGBA8, drawn into
// the frame's texture. The same maths as `video::to_rgba` (its CPU reference): the
// chroma taps in quarters, bilinear in integers, then the matrix in floats.
//
// sg_planes (R16UI): rows 0..h are Y'; rows h..h+ch hold Cb at x 0..cw and Cr at
// x cw..2cw. Output row r is frame row r, or h-1-r with sg_vflip.
uniform highp usampler2D sg_planes;
uniform ivec2 sg_size;
uniform ivec2 sg_csize;
uniform ivec2 sg_sub;
uniform ivec2 sg_half;
uniform bool sg_mono;
uniform bool sg_vflip;
// (Y' offset, Y' range, Cb/Cr midpoint, Cb/Cr range), (Kr, Kb).
uniform vec4 sg_range;
uniform vec2 sg_k;
layout(location = 0) out vec4 shotglass_out;

// Chroma taps along one axis for output sample i: (index, next index, weight of the
// next out of 4), as `video::taps`.
ivec3 sg_taps(int i, int sub, int half_, int cn) {
    if (sub == 0) return ivec3(i, i, 0);
    int q = 2 * i - half_;
    int i0 = q >= 0 ? q / 4 : -((3 - q) / 4);
    int f = q - 4 * i0;
    return ivec3(clamp(i0, 0, cn - 1), clamp(i0 + 1, 0, cn - 1), f);
}

uint sg_at(int x, int y) {
    return texelFetch(sg_planes, ivec2(x, y), 0).r;
}

float sg_up(int xoff, ivec3 tx, ivec3 ty) {
    int h = sg_size.y;
    uint fx = uint(tx.z), fy = uint(ty.z);
    uint top = sg_at(xoff + tx.x, h + ty.x) * (4u - fx) + sg_at(xoff + tx.y, h + ty.x) * fx;
    uint bot = sg_at(xoff + tx.x, h + ty.y) * (4u - fx) + sg_at(xoff + tx.y, h + ty.y) * fx;
    return float(top * (4u - fy) + bot * fy) / 16.0;
}

float sg_q8(float v) {
    return floor(clamp(v, 0.0, 1.0) * 255.0 + 0.5) / 255.0;
}

void main() {
    int x = int(gl_FragCoord.x);
    int r = int(gl_FragCoord.y);
    int y = sg_vflip ? sg_size.y - 1 - r : r;
    float l = (float(sg_at(x, y)) - sg_range.x) / sg_range.y;
    if (sg_mono) {
        float g = sg_q8(l);
        shotglass_out = vec4(g, g, g, 1.0);
        return;
    }
    ivec3 tx = sg_taps(x, sg_sub.x, sg_half.x, sg_csize.x);
    ivec3 ty = sg_taps(y, sg_sub.y, sg_half.y, sg_csize.y);
    float cb = (sg_up(0, tx, ty) - sg_range.z) / sg_range.w;
    float cr = (sg_up(sg_csize.x, tx, ty) - sg_range.z) / sg_range.w;
    float kr = sg_k.x, kb = sg_k.y;
    float kg = 1.0 - kr - kb;
    float red = l + 2.0 * (1.0 - kr) * cr;
    float blue = l + 2.0 * (1.0 - kb) * cb;
    float green = (l - kr * red - kb * blue) / kg;
    shotglass_out = vec4(sg_q8(red), sg_q8(green), sg_q8(blue), 1.0);
}
