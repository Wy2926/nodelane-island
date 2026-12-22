struct Blob {
    float2 center, half_size;
    float radius, exponent, opacity;
    uint layer;
    float4 stroke;               // RGB and top alpha
    float bottom, key_y, key_sigma, key_alpha;
    float contact_y, contact_sigma, contact_alpha;
    uint background;
    uint role;
    uint pad0, pad1, pad2;
};
struct Coupling { uint a, b; float k; uint layer; };
cbuffer Scene : register(b0) {
    uint count, groups, links, raster_pass;
    uint layers;
    float focus_width;
    uint flat_slot;
    float flat_edge;
    Blob blobs[8];
    Coupling edges[7];
    float4 backdrop_map;
    uint4 style;
};
Texture2DArray<float4> content : register(t0);
Texture2D<float4> backdrop_tex : register(t1);
SamplerState backdrop_sampler : register(s0);
static const uint FOCUS_RING = 1, MENU = 2;
static const uint ROLE_COMPACT = 0, ROLE_PANEL = 1;
static const float WASH_MAX = 0.30;

float4 vertex(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
// (implicit distance, analytic gradient in physical pixel coordinates).
float3 contour(float2 p, Blob b, float edge) {
    // 与 Contour::shape_at 一致，只收紧贴边一侧的圆角。
    if ((b.half_size.x < b.half_size.y ? p.x : p.y) * edge > 0) b.radius *= 1 - abs(edge);
    float2 q = abs(p) - (b.half_size - b.radius);
    float2 c = max(q, 0);
    float2 direction = sign(p);
    if (max(c.x,c.y) == 0) {
        // 平角的两个距离相等时优先取贴边法线，端点也不画亮线。
        bool side = edge != 0 && b.half_size.x < b.half_size.y;
        return (side ? q.x >= q.y : q.x > q.y)
            ? float3(q.x - b.radius, direction.x, 0)
            : float3(q.y - b.radius, 0, direction.y);
    }
    float n=b.exponent;
    float arc = n==2 ? length(c) : pow(dot(pow(c,n),float2(1,1)),1/n);
    float2 normal = n==2 ? c/arc : pow(abs(c/arc),n-1);
    return float3(arc-b.radius, normal*direction);
}
float distance_px(float3 field) { return field.x / max(length(field.yz),1e-4); }
float coverage(float d) { return 1.0 - smoothstep(-0.5, 0.5, d); }
float gaussian_tail(float x) { return rcp(1.0 + exp(1.59576912 * x * (1.0 + 0.044715 * x * x))); }
float shadow(float3 d, float sigma) {
    float tail = gaussian_tail(2.0);
    return saturate((gaussian_tail(clamp(distance_px(d)/sigma,-2,2))-tail)/(1.0-2.0*tail));
}
float3 bridge(float3 a, float3 b, float k, float h) {
    float3 field = lerp(b,a,h);
    field.x -= k*h*(1-h);
    return field;
}

float3 sample_backdrop(float2 canvas_px, float radius) {
    float2 uv = backdrop_map.xy + canvas_px * backdrop_map.zw;
    float2 step_uv = backdrop_map.zw * (radius * 0.33);
    float3 sum = 0;
    float weight_sum = 0;
    [unroll] for (int j = -3; j <= 3; ++j) {
        [unroll] for (int i = -3; i <= 3; ++i) {
            float2 o = float2(i, j);
            float w = exp(-0.5 * dot(o, o) / 2.56);
            sum += backdrop_tex.SampleLevel(backdrop_sampler, uv + o * step_uv, 0.0).rgb * w;
            weight_sum += w;
        }
    }
    return sum / weight_sum;
}

float4 pixel(float4 position : SV_Position) : SV_Target {
    // These top-level visuals are outside the cluster silhouette mask.
    if (raster_pass == FOCUS_RING) {
        Blob ring = blobs[0];
        float d = distance_px(contour(position.xy - ring.center, ring, 0));
        float alpha = coverage(abs(d) - focus_width * 0.5) * ring.opacity * ring.stroke.a;
        return float4(ring.stroke.rgb, 1) * alpha;
    }
    if (raster_pass == MENU) {
        // Composite the menu (including its text) at group opacity.
        return content.Load(int4(position.xy, 0, 0)) * blobs[0].opacity;
    }
    float3 distances[8], strokes[8];
    float opacities[8];
    float4 result = 0;
    float ui_scale = max(style.w * 0.01, 0.5);
    [loop] for (uint group=0; group<groups; ++group) {
        float nearest=1e20, opacity=0, base=0, shade=0;
        float3 stroke=0, field=0;
        float3 decor=0;
        float decor_a=0;
        float occupied=0;
        uint role = ROLE_COMPACT;
        float2 nearest_p=0, nearest_half=1;
        [loop] for (uint i=0; i<count; ++i) {
            Blob b = blobs[i];
            if (b.layer != group) continue;
            role = max(role, b.role);
            float2 p = position.xy - b.center;
            float edge = i == flat_slot ? flat_edge : 0;
            float3 d = contour(p,b,edge);
            distances[i] = d;
            float local_d = distance_px(d);
            float individual = coverage(local_d)*b.opacity;
            // 只在所属 Blob 内侧铺底，避让锚点、间隙与单物理像素描边。
            [branch] if (layers > groups) {
                if (b.background == 0) {
                    occupied = max(occupied, individual);
                } else {
                    float4 bg = content.Load(int4(position.xy, b.background, 0));
                    // 各画布已有动效透明度，多层叠加后仍不能超出底面的预乘上限。
                    float mask = coverage(local_d + 1) * min(1, b.opacity / max(bg.a, 1e-4));
                    decor = bg.rgb*mask + decor*(1-individual);
                    decor_a = bg.a*mask + decor_a*(1-individual);
                }
            }
            base = individual + base*(1-individual);
            float key = shadow(contour(p-float2(0,b.key_y),b,edge),b.key_sigma)*b.key_alpha;
            float contact = shadow(contour(p-float2(0,b.contact_y),b,edge),b.contact_sigma)*b.contact_alpha;
            float s = (key + (1-key)*contact)*b.opacity;
            shade = s + shade*(1-s);
            float t = saturate(0.5 + p.y / max(2*b.half_size.y,1e-4));
            strokes[i] = b.stroke.rgb * lerp(b.stroke.a,b.bottom,t) * b.opacity;
            // 贴合处不留亮线，侧边和朝向工作区的圆角仍保留内描边。
            strokes[i] *= 1 - saturate(edge * (b.half_size.x < b.half_size.y ? d.y : d.z));
            opacities[i] = b.opacity;
            if (d.x <= nearest) {
                nearest = d.x;
                field = d;
                stroke = strokes[i];
                opacity = b.opacity;
                nearest_p = p;
                nearest_half = max(b.half_size, float2(1, 1));
            }
        }
        [loop] for (uint j=0; j<links; ++j) {
            Coupling e = edges[j];
            if (e.layer == group) {
                float3 a=distances[e.a], b=distances[e.b];
                float h = e.k <= 1e-4 ? step(a.x,b.x) : saturate(0.5+0.5*(b.x-a.x)/e.k);
                field = bridge(a,b,e.k,h);
                stroke = lerp(strokes[e.b],strokes[e.a],h);
                opacity = lerp(opacities[e.b],opacities[e.a],h);
                strokes[e.b]=stroke;
                opacities[e.b]=opacity;
                distances[e.b] = field;
            }
        }
        float d = distance_px(field);
        float cover = coverage(d);
        float fill = max(base,cover*opacity);
        float4 ink = content.Load(int4(position.xy,group,0));
        float rim = cover-coverage(d+1);
        // 内容已带自身动效的透明度。
        float ink_a = ink.a*cover;
        float3 decor_final = decor*(1-occupied);
        float decor_alpha = saturate(decor_a*(1-occupied));
        if (role == ROLE_PANEL && style.x == 0) {
            // 纯黑外观下的分离展开卡：宿主实色面板，不读取 backdrop_tex，不做折射/模糊/光带。
            float3 base_rgb = float3(0.023529, 0.031373, 0.050980); // #06080D
            float bg_a = saturate(decor_alpha);
            float wash_a = min(bg_a * WASH_MAX, WASH_MAX);
            float3 wash_rgb = decor * WASH_MAX;
            float3 rgb = base_rgb * (1.0 - wash_a) + wash_rgb;
            float3 stroke_rgb = stroke * rim;
            float op = opacity;
            float card_ink_a = ink_a * op;
            float panel_a = cover * op;
            float3 premul = rgb * panel_a * (1.0 - card_ink_a)
                + ink.rgb * cover * op
                + stroke_rgb * (1.0 - card_ink_a);
            float4 layer = float4(premul, panel_a * (1.0 - card_ink_a) + card_ink_a);
            layer.a += shade * (1.0 - layer.a);
            result = layer + result * (1.0 - layer.a);
        } else {
            // style.x：0 纯黑，1 亚克力，2 液态玻璃。默认纯黑保留原逐像素合成公式。
            uint material = style.x;
            if (material == 0) {
                float3 surface = stroke*rim + decor_final;
                float4 layer = float4(ink.rgb*cover + surface*(1-ink_a), ink_a + fill*(1-ink_a));
                layer.a += shade*(1-layer.a);
                result = layer + result*(1-layer.a);
            } else {
                float2 n = clamp(nearest_p / nearest_half, -1.5, 1.5);
                float t = saturate(0.5 + 0.5 * n.y);
                float3 color;
                float fill_alpha;
                float3 glow = 0;
                float facing = saturate(dot(normalize(field.yz + 1e-4), normalize(float2(-0.45, -1.0))));
                if (style.y != 0) {
                    // 真实桌面透射：采样桌面帧做高斯模糊；玻璃另加边缘折射、色散与轻微放大。
                    float radius = (material == 1 ? 26.0 : 5.5) * ui_scale;
                    float2 sample_px = position.xy;
                    float2 outward = normalize(field.yz + 1e-4);
                    float bend = 0.0;
                    if (material == 2) {
                        float depth = max(22.0 * ui_scale, 1.0);
                        float edge_t = saturate(-d / depth);
                        bend = (1.0 - edge_t) * (1.0 - edge_t);
                        // 边缘聚焦折射：越靠近轮廓越向内弯折，形成凸透镜放大与流动感。
                        sample_px -= outward * (bend * 15.0 * ui_scale);
                        sample_px -= nearest_p * 0.035;
                    }
                    float3 desktop = sample_backdrop(sample_px, radius);
                    if (material == 2) {
                        // 边缘色散：红/蓝通道沿径向错开，形成轻微棱镜彩边。
                        float2 uv = backdrop_map.xy + sample_px * backdrop_map.zw;
                        float2 radial = length(nearest_p) > 1e-3
                            ? normalize(nearest_p)
                            : float2(0.6, 0.8);
                        float spread = (bend * 5.5 + 0.45) * ui_scale;
                        float2 texel = backdrop_map.zw * spread;
                        float3 fringe = float3(
                            backdrop_tex.SampleLevel(backdrop_sampler, uv + radial * texel, 0.0).r,
                            desktop.g,
                            backdrop_tex.SampleLevel(backdrop_sampler, uv - radial * texel, 0.0).b
                        );
                        desktop = lerp(desktop, fringe, saturate(0.12 + 0.70 * bend));
                    }
                    float luma = dot(desktop, float3(0.2126, 0.7152, 0.0722));
                    // 亮桌面自动压暗保证白字可读；暗桌面保留更高透射率让玻璃明显。
                    float scrim = saturate((luma - 0.42) * 1.7) * 0.82;
                    if (material == 1) {
                        desktop = lerp(float3(luma, luma, luma), desktop, 1.32);
                        float base_tint = lerp(0.26, 0.38, t);
                        float tint = scrim + base_tint * (1.0 - scrim);
                        color = lerp(desktop, float3(0.045, 0.055, 0.075), tint);
                        float grain = (frac(sin(dot(floor(position.xy), float2(12.9898, 78.233))) * 43758.5453) - 0.5) * 0.022;
                        color += grain;
                        color += float3(0.20, 0.22, 0.26) * (0.075 + 0.045 * (1 - t));
                        float edge = saturate(1.0 - abs(d) / 3.0);
                        glow = float3(0.74, 0.82, 0.94) * (edge * (0.18 + 0.26 * facing) * cover * opacity);
                    } else {
                        // 液态玻璃：更清澈的色彩透射、轻微提饱和与提亮度，亮桌面用自适应暗幕兜底。
                        desktop = lerp(float3(luma, luma, luma), desktop, 1.18);
                        desktop = saturate(desktop * 1.06 + 0.015);
                        float glass_scrim = saturate((luma - 0.50) * 1.55) * 0.68;
                        float base_tint = lerp(0.10, 0.20, t);
                        float tint = glass_scrim + base_tint * (1.0 - glass_scrim);
                        color = lerp(desktop, float3(0.022, 0.044, 0.090), tint);
                        // 顶部冷色透光与底部轻微提亮，让厚度变化可见。
                        color += float3(0.58, 0.78, 1.0) * ((1.0 - t) * 0.085);
                        color += float3(0.35, 0.55, 0.85) * (t * 0.035);
                        float diagonal = n.x * 0.72 + n.y * 0.69;
                        float b1 = (diagonal + 0.40) * 1.55;
                        float b2 = (diagonal - 0.62) * 2.6;
                        float band = exp(-b1 * b1) * 0.075 + exp(-b2 * b2) * 0.040;
                        color += float3(0.66, 0.84, 1.0) * band;
                        float edge_px = abs(d);
                        float rim_soft = exp(-edge_px / max(4.0 * ui_scale, 1.0));
                        float rim_sharp = exp(-edge_px / max(1.35 * ui_scale, 1.0));
                        float spec = pow(saturate(facing), 2.4);
                        float reverse = saturate(dot(outward, normalize(float2(0.55, 0.85))));
                        glow = float3(0.72, 0.90, 1.0) * (rim_soft * (0.15 + 0.34 * spec) * cover * opacity);
                        glow += float3(0.90, 0.97, 1.0) * (rim_sharp * (0.10 + 0.78 * spec) * cover * opacity);
                        glow += float3(0.58, 0.40, 1.0) * (rim_soft * reverse * 0.28 * cover * opacity);
                        // 沿上缘内侧的弧形高光与柔和的底部内阴影。
                        float top_sheen = exp(-pow((d + 5.0 * ui_scale) / max(2.6 * ui_scale, 1.0), 2.0))
                            * saturate(-n.y * 0.85 + 0.25) * saturate(0.25 + facing);
                        color += float3(0.78, 0.90, 1.0) * (top_sheen * 0.16);
                        float inner = saturate(1.0 - edge_px / max(9.0 * ui_scale, 1.0));
                        color *= 1.0 - inner * (0.05 + 0.12 * t);
                    }
                    fill_alpha = 1.0;
                } else if (material == 1) {
                    // 采样不可用时的回退：深石板底、顶部微亮、细颗粒与左上高光边。
                    color = lerp(float3(0.105, 0.122, 0.160), float3(0.034, 0.043, 0.064), t);
                    float grain = (frac(sin(dot(floor(position.xy), float2(12.9898, 78.233))) * 43758.5453) - 0.5) * 0.028;
                    color += grain;
                    fill_alpha = lerp(0.88, 0.93, t);
                    color += float3(0.62, 0.70, 0.82) * ((1 - t) * 0.045);
                    float edge = saturate(1.0 - abs(d) / 2.0);
                    glow = float3(0.72, 0.80, 0.92) * (edge * (0.14 + 0.20 * facing) * cover * opacity);
                } else {
                    // 采样不可用时的回退：更清澈的冰蓝半透底、弧形上缘高光与棱镜亮边。
                    float2 outward = normalize(field.yz + 1e-4);
                    float edge_px = abs(d);
                    color = lerp(float3(0.145, 0.205, 0.330), float3(0.032, 0.060, 0.125), t);
                    fill_alpha = lerp(0.70, 0.80, t);
                    float diagonal = n.x * 0.72 + n.y * 0.69;
                    float b1 = (diagonal + 0.40) * 1.55;
                    float b2 = (diagonal - 0.62) * 2.6;
                    float band = exp(-b1 * b1) * 0.085 + exp(-b2 * b2) * 0.040;
                    color += float3(0.66, 0.84, 1.0) * band;
                    fill_alpha = min(0.86, fill_alpha + band * 0.10);
                    float top_sheen = exp(-pow((d + 5.0 * ui_scale) / max(2.4 * ui_scale, 1.0), 2.0))
                        * saturate(-n.y * 0.85 + 0.25) * saturate(0.3 + facing);
                    color += float3(0.78, 0.90, 1.0) * (top_sheen * 0.17);
                    float rim_soft = exp(-edge_px / max(3.6 * ui_scale, 1.0));
                    float rim_sharp = exp(-edge_px / max(1.4 * ui_scale, 1.0));
                    float spec = pow(saturate(facing), 2.2);
                    float reverse = saturate(dot(outward, normalize(float2(0.55, 0.85))));
                    glow = float3(0.72, 0.88, 1.0) * (rim_soft * (0.18 + 0.34 * spec) * cover * opacity);
                    glow += float3(0.90, 0.97, 1.0) * (rim_sharp * (0.12 + 0.62 * spec) * cover * opacity);
                    glow += float3(0.58, 0.42, 1.0) * (rim_soft * reverse * 0.22 * cover * opacity);
                    float inner = saturate(1.0 - edge_px / max(8.0 * ui_scale, 1.0));
                    color *= 1.0 - inner * (0.05 + 0.11 * t);
                }
                float fill_a = fill_alpha * cover * opacity;
                // 插件全幅背景以预乘 Alpha 覆盖材质底色，再叠加边缘高光；不能与桌面透射相加。
                float3 base_rgb = color * fill_a * (1.0 - decor_alpha) + decor_final;
                float base_a = fill_a * (1.0 - decor_alpha) + decor_alpha;
                base_rgb += glow + stroke * rim;
                float4 layer = float4(ink.rgb*cover + base_rgb*(1-ink_a), ink_a + base_a*(1-ink_a));
                layer.a += shade*(1-layer.a);
                result = layer + result*(1-layer.a);
            }
        }
    }
    return result;
}
