struct Parameters {
    bounds: vec4<f32>,
    // mode, mode argument, angle or seed, mask kind or cell size
    // Composites (modes 0-4) take 0 full, 1 rounded backdrop clip or 2 blend-only as argument;
    // a backdrop clip takes its opacity third.
    options: vec4<f32>,
    // Gradient center, stop count and color space, or backdrop clip radii.
    center: vec4<f32>,
    rows: array<vec4<f32>,4>,
    bias: vec4<f32>,
    stops: array<vec4<f32>, 512>,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var backdrop: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: Parameters;

fn gradient_word(index: u32) -> vec4<f32> { return params.stops[index]; }

fn stop_color(index: u32) -> vec4<f32> {
    let hsla = gradient_word(index * 2u);
    let unit = clamp(abs(fract(vec3<f32>(hsla.x, hsla.x + 2.0/3.0, hsla.x + 1.0/3.0)) * 6.0 - 3.0) - 1.0, vec3<f32>(0.0), vec3<f32>(1.0));
    let rgb = (unit - 0.5) * hsla.y * (1.0 - abs(2.0 * hsla.z - 1.0)) + hsla.z;
    var color = rgb;
    if params.center.w == 1.0 {
        let linear = pow(max(rgb, vec3<f32>(0.0)), vec3<f32>(2.2));
        let cone = vec3<f32>(dot(linear, vec3<f32>(0.4122214708,0.5363325363,0.0514459929)), dot(linear, vec3<f32>(0.2119034982,0.6806995451,0.1073969566)), dot(linear, vec3<f32>(0.0883024619,0.2817188376,0.6299787005)));
        let root = pow(cone, vec3<f32>(1.0/3.0));
        color = vec3<f32>(dot(root,vec3<f32>(0.2104542553,0.7936177850,-0.0040720468)),dot(root,vec3<f32>(1.9779984951,-2.4285922050,0.4505937099)),dot(root,vec3<f32>(0.0259040371,0.7827717662,-0.8086757660)));
    }
    return vec4<f32>(color * hsla.w, hsla.w);
}

fn gradient_fill(position: vec2<f32>) -> vec4<f32> {
    let count = u32(params.center.z);
    if count == 0u { return vec4<f32>(0.0); }
    let size = max(params.bounds.zw, vec2<f32>(0.0001));
    let local = position - params.bounds.xy;
    let angle = radians(params.options.z);
    let direction = vec2<f32>(sin(angle), -cos(angle));
    var ratio = dot(local - size * 0.5, direction) / max(dot(abs(direction),size),0.0001) + 0.5;
    if params.options.w == 2.0 {
        let center = params.center.xy * size;
        ratio = length((local - center) / max(max(center,size-center)*sqrt(2.0),vec2<f32>(0.0001)));
    } else if params.options.w == 3.0 {
        let offset = local - params.center.xy * size;
        ratio = fract((atan2(offset.x,-offset.y)-angle)/6.28318530718);
    }
    // Upper-bound search selects the last coincident stop at a hard edge.
    var low = 0u;
    var high = count;
    while low < high {
        let middle = low + (high-low)/2u;
        if gradient_word(middle*2u+1u).x <= ratio { low=middle+1u; }
        else { high=middle; }
    }
    let left = select(0u,low-1u,low>0u);
    let right = min(low,count-1u);
    let start = gradient_word(left*2u+1u).x;
    let end = gradient_word(right*2u+1u).x;
    let amount = select(0.0,clamp((ratio-start)/max(end-start,0.000001),0.0,1.0),end>start);
    let interpolated = mix(stop_color(left),stop_color(right),amount);
    var rgb = interpolated.rgb/max(interpolated.a,0.00001);
    if params.center.w == 1.0 {
        let root = vec3<f32>(rgb.x+0.3963377774*rgb.y+0.2158037573*rgb.z,rgb.x-0.1055613458*rgb.y-0.0638541728*rgb.z,rgb.x-0.0894841775*rgb.y-1.2914855480*rgb.z);
        let cone = root*root*root;
        rgb = pow(max(vec3<f32>(dot(cone,vec3<f32>(4.0767416621,-3.3077115913,0.2309699292)),dot(cone,vec3<f32>(-1.2684380046,2.6097574011,-0.3413193965)),dot(cone,vec3<f32>(-0.0041960863,-0.7034186147,1.7076147010))),vec3<f32>(0.0)),vec3<f32>(1.0/2.2));
    }
    // Dither only at the final target conversion; stop data stays full precision.
    var hash = u32(position.x) * 1664525u + u32(position.y) * 1013904223u;
    hash = (hash ^ (hash >> 16u)) * 2246822519u;
    // A flat endpoint has no interpolation bands. Keep it constant under grain.
    let dither = select(0.0, (f32(hash & 255u) / 255.0 - 0.5) / 255.0, left != right);
    return vec4<f32>(clamp(rgb + dither,vec3<f32>(0.0),vec3<f32>(1.0))*interpolated.a,interpolated.a);
}

@vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}


fn read_pixel(p:vec2<i32>) -> vec4<f32> {
    let c = textureLoad(source,p,0);
    return vec4<f32>(c.rgb*c.a,c.a);
}

@fragment fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p=vec2<i32>(position.xy);
    let color=textureLoad(source,p,0);
    let mode=u32(params.options.x);
    if mode==12u {return vec4<f32>(color.rgb/max(color.a,0.00001),color.a);}
    if mode==5u || mode==6u || mode==13u {
        let c=gradient_fill(position.xy);
        if mode==6u {return vec4<f32>(color.rgb,color.a*c.a);}
        return vec4<f32>(c.rgb/max(c.a,0.00001),select(c.a,c.a*color.a,mode==13u));
    }
    if mode==7u {
        let m=mat4x4<f32>(params.rows[0],params.rows[1],params.rows[2],params.rows[3]);
        return color*m+params.bias;
    }
    if mode==8u || mode==14u {
        let origin=select(vec2<f32>(0.),params.bounds.xy,mode==14u);
        let cell = vec2<u32>((position.xy-origin) / params.options.w);
        var hash=cell.x*1664525u+cell.y*1013904223u+bitcast<u32>(params.options.z);
        hash=(hash^(hash>>16u))*2246822519u;
        if mode==14u {return vec4<f32>(color.rgb,color.a*f32(hash&65535u)/65535.0);}
        let noise=(f32(hash&65535u)/65535.0-0.5)*params.options.y;
        return vec4<f32>(color.rgb+noise,color.a);
    }
    if mode==9u || mode==10u {
        let sigma=params.options.y;
        let radius=i32(ceil(3.0*sigma));
        var sum=vec4<f32>(0.0);
        var weight=0.0;
        for(var i=-radius;i<=radius;i++){
            let w=exp(-0.5*f32(i*i)/(sigma*sigma));
            let q=p+select(vec2<i32>(0,i),vec2<i32>(i,0),mode==9u);
            if all(q>=vec2<i32>(0)) && all(q<vec2<i32>(textureDimensions(source))) {sum+=read_pixel(q)*w;}
            weight+=w;
        }
        return vec4<f32>(sum.rgb/max(sum.a,0.00001),sum.a/weight);
    }
    let src=read_pixel(p);
    var dst=textureLoad(backdrop,p,0);
    if mode==11u {
        let q=p-vec2<i32>(round(params.options.zw));
        var a=0.0;
        if all(q>=vec2<i32>(0)) && all(q<vec2<i32>(textureDimensions(backdrop))) {a=textureLoad(backdrop,q,0).a;}
        dst=vec4<f32>(params.bias.rgb,params.bias.a*a);
    }
    dst=vec4<f32>(dst.rgb*dst.a,dst.a);
    let s = src.rgb / max(src.a, 0.00001);
    let d = dst.rgb / max(dst.a, 0.00001);
    var blended = s;
    switch u32(params.options.x) {
        case 1u: { blended = s * d; }
        case 2u: { blended = s + d - s * d; }
        case 3u: { blended = select(2.0 * s * d, 1.0 - 2.0 * (1.0 - s) * (1.0 - d), d > vec3<f32>(0.5)); }
        case 4u: { blended = abs(d - s); }
        default: {}
    }
    // A blend-only group is drawn source-over this backdrop afterwards, so mix the blend result
    // into the source by backdrop alpha and keep the source coverage.
    if mode<=4u && params.options.y==2. {
        return vec4<f32>(s*(1.0-dst.a)+blended*dst.a,src.a);
    }
    // Premultiplied source-over, including transparent backdrop contributions.
    let rgb = src.rgb * (1.0 - dst.a) + src.a * dst.a * blended + dst.rgb * (1.0 - src.a);
    let alpha=src.a+dst.a*(1.0-src.a);
    var result=vec4<f32>(rgb,alpha);
    // A filtered backdrop replaces earlier paint only inside the rounded element bounds.
    if mode<=4u && params.options.y==1. {
        let half=params.bounds.zw*0.5;
        let q=position.xy-params.bounds.xy-half;
        let radii=params.center;
        var radius=select(select(radii.w,radii.z,q.x>0.0),select(radii.x,radii.y,q.x>0.0),q.y<0.0);
        radius=min(radius,min(half.x,half.y));
        let d=abs(q)-half+radius;
        let distance=length(max(d,vec2<f32>(0.0)))+min(max(d.x,d.y),0.0)-radius;
        result=mix(src,result,clamp(0.5-distance,0.0,1.0)*params.options.z);
    }
    return vec4<f32>(result.rgb/max(result.a,0.00001),result.a);
}
