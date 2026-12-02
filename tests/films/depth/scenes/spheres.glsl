// Spheres on a checker floor, seen by a camera trucking along x at uSpeed units per
// second. Writes the ray distance as depth and the screen-space motion of the hit
// point since one frame interval ago (the camera iTimeDelta earlier) as velocity.

const float FOCAL = 1.5;

float map(vec3 p) {
  float d = p.y;
  d = min(d, length(p - vec3(0.0, 1.0, 3.0)) - 1.0);
  d = min(d, length(p - vec3(-2.6, 0.7, 6.0)) - 0.7);
  d = min(d, length(p - vec3(2.4, 1.3, 9.0)) - 1.3);
  d = min(d, length(p - vec3(-1.2, 0.5, 13.0)) - 0.5);
  d = min(d, length(p - vec3(4.0, 0.9, 4.5)) - 0.9);
  return d;
}

vec3 normalAt(vec3 p) {
  vec2 e = vec2(1e-3, 0.0);
  return normalize(vec3(map(p + e.xyy) - map(p - e.xyy), map(p + e.yxy) - map(p - e.yxy),
                        map(p + e.yyx) - map(p - e.yyx)));
}

vec2 project(vec3 q) { return q.xy / q.z * FOCAL; }

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
  vec3 ro = vec3(-1.0 + uSpeed * iTime, 1.4, -3.0);
  vec3 rd = normalize(vec3(uv, FOCAL));
  vec3 col = mix(vec3(0.75, 0.82, 0.9), vec3(0.35, 0.5, 0.75), clamp(uv.y * 2.0, 0.0, 1.0));
  float t = 0.0;
  bool hit = false;
  for (int i = 0; i < 128; i++) {
    float d = map(ro + rd * t);
    if (d < 1e-3 * (1.0 + t)) {
      hit = true;
      break;
    }
    t += d;
    if (t > 80.0) break;
  }
  if (hit) {
    vec3 p = ro + rd * t;
    vec3 n = normalAt(p);
    float lit = max(dot(n, normalize(vec3(0.5, 0.9, -0.4))), 0.0);
    vec3 base = p.y < 0.02 ? vec3(0.25 + 0.5 * mod(floor(p.x) + floor(p.z), 2.0))
                           : vec3(0.9, 0.45, 0.25);
    col = base * (0.2 + 0.8 * lit);
    SG_DEPTH(t);
    vec3 prev = ro - vec3(uSpeed * iTimeDelta, 0.0, 0.0);
    SG_VELOCITY(project(p - ro) - project(p - prev));
  }
  fragColor = vec4(col, 1.0);
}
