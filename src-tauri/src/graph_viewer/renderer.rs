use std::borrow::Cow;
use std::num::NonZeroU64;
use std::sync::Arc;

use eframe::egui::{Color32, PaintCallback, Rect, Vec2};
use eframe::egui_wgpu::{self, wgpu, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor};

const GRAPH_WGSL: &str = r#"
struct CameraUniform {
    cam_center: vec2<f32>,
    cam_zoom: f32,
    min_node_px: f32,
    half_size: vec2<f32>,
    max_node_px: f32,
    edge_half_width_px: f32,
};

@group(0) @binding(0)
var<uniform> cam: CameraUniform;

struct EdgeInstanceIn {
    @location(0) p1_world: vec2<f32>,
    @location(1) p2_world: vec2<f32>,
    @location(2) color: vec4<f32>,
};

struct EdgeVertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) edge_dist_px: f32,
    @location(2) core_half_w: f32,
};

@vertex
fn vs_edge(
    @builtin(vertex_index) vid: u32,
    inst: EdgeInstanceIn,
) -> EdgeVertexOut {
    var quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(1.0,  1.0),
        vec2<f32>(0.0, -1.0),
        vec2<f32>(1.0,  1.0),
        vec2<f32>(0.0,  1.0),
    );
    let q = quad[vid];
    let s1 = (inst.p1_world - cam.cam_center) * cam.cam_zoom;
    let s2 = (inst.p2_world - cam.cam_center) * cam.cam_zoom;
    let diff = s2 - s1;
    let len = max(length(diff), 0.001);
    let dir = diff / len;
    let perp = vec2<f32>(-dir.y, dir.x);
    let core_half_w = cam.edge_half_width_px;
    let pad_half_w = core_half_w + 0.65;

    let pt = mix(s1, s2, q.x) + perp * (q.y * pad_half_w);
    let ndc = vec2<f32>(pt.x / cam.half_size.x, -pt.y / cam.half_size.y);

    var out: EdgeVertexOut;
    out.clip_pos = vec4<f32>(ndc, 0.0, 1.0);
    out.color = inst.color;
    out.edge_dist_px = q.y * pad_half_w;
    out.core_half_w = core_half_w;
    return out;
}

@fragment
fn fs_edge(in: EdgeVertexOut) -> @location(0) vec4<f32> {
    let d = abs(in.edge_dist_px);
    let inner = max(in.core_half_w - 0.35, 0.1);
    let outer = in.core_half_w + 0.65;
    let alpha = 1.0 - smoothstep(inner, outer, d);
    if (alpha <= 0.002) {
        discard;
    }
    return in.color * alpha;
}

struct NodeInstanceIn {
    @location(0) world_pos: vec2<f32>,
    @location(1) radius_world: f32,
    @location(2) color: vec4<f32>,
};

struct NodeVertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) local_uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) radius_px: f32,
};

@vertex
fn vs_node(
    @builtin(vertex_index) vid: u32,
    inst: NodeInstanceIn,
) -> NodeVertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    let corner = corners[vid];
    let r_px = clamp(inst.radius_world * cam.cam_zoom, cam.min_node_px, cam.max_node_px);
    let pad_px = r_px + 2.2;
    let rel = (inst.world_pos - cam.cam_center) * cam.cam_zoom + corner * pad_px;
    let ndc = vec2<f32>(rel.x / cam.half_size.x, -rel.y / cam.half_size.y);

    var out: NodeVertexOut;
    out.clip_pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_uv = corner * (pad_px / r_px);
    out.color = inst.color;
    out.radius_px = r_px;
    return out;
}

@fragment
fn fs_node(in: NodeVertexOut) -> @location(0) vec4<f32> {
    let dist_px = length(in.local_uv) * in.radius_px;
    let r = in.radius_px;
    let rim_outer = r + 1.1;
    let outer_cov = 1.0 - smoothstep(rim_outer - 0.5, rim_outer + 0.7, dist_px);
    if (outer_cov <= 0.002) {
        discard;
    }
    let fill_mix = 1.0 - smoothstep(r - 0.7, r + 0.4, dist_px);
    let a = in.color.a;
    let rim_a = 0.85 * a * smoothstep(0.35, 0.85, a);
    let rim_premul = vec4<f32>(0.035 * rim_a, 0.055 * rim_a, 0.102 * rim_a, rim_a);
    let col = mix(rim_premul, in.color, fill_mix);
    return col * outer_cov;
}
"#;

const EDGE_INSTANCE_STRIDE: usize = 8 * 4;
const NODE_INSTANCE_STRIDE: usize = 7 * 4;
const UNIFORM_SIZE: usize = 8 * 4;

pub struct GraphGpuPayload {
    pub version: u64,
    pub edge_instance_bytes: Vec<u8>,
    pub edge_instance_count: u32,
    pub node_instance_bytes: Vec<u8>,
    pub node_instance_count: u32,
}

impl GraphGpuPayload {
    pub fn build(
        version: u64,
        edges: &[(Vec2, Vec2, Color32)],
        nodes: &[(Vec2, f32, Color32)],
    ) -> Self {
        let mut edge_instance_bytes = Vec::with_capacity(edges.len() * EDGE_INSTANCE_STRIDE);
        for &(p1, p2, col) in edges {
            let rgba = premul_rgba(col);
            push_edge_instance(&mut edge_instance_bytes, p1, p2, rgba);
        }

        let mut node_instance_bytes = Vec::with_capacity(nodes.len() * NODE_INSTANCE_STRIDE);
        for &(pos, radius, col) in nodes {
            let rgba = premul_rgba(col);
            push_node_instance(&mut node_instance_bytes, pos, radius, rgba);
        }

        Self {
            version,
            edge_instance_bytes,
            edge_instance_count: edges.len() as u32,
            node_instance_bytes,
            node_instance_count: nodes.len() as u32,
        }
    }
}

fn premul_rgba(c: Color32) -> [f32; 4] {
    [
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0,
        c.a() as f32 / 255.0,
    ]
}

fn push_edge_instance(buf: &mut Vec<u8>, p1: Vec2, p2: Vec2, rgba: [f32; 4]) {
    buf.extend_from_slice(&p1.x.to_ne_bytes());
    buf.extend_from_slice(&p1.y.to_ne_bytes());
    buf.extend_from_slice(&p2.x.to_ne_bytes());
    buf.extend_from_slice(&p2.y.to_ne_bytes());
    for c in rgba {
        buf.extend_from_slice(&c.to_ne_bytes());
    }
}

fn push_node_instance(buf: &mut Vec<u8>, pos: Vec2, radius: f32, rgba: [f32; 4]) {
    buf.extend_from_slice(&pos.x.to_ne_bytes());
    buf.extend_from_slice(&pos.y.to_ne_bytes());
    buf.extend_from_slice(&radius.to_ne_bytes());
    for c in rgba {
        buf.extend_from_slice(&c.to_ne_bytes());
    }
}

fn uniform_bytes(
    cam_center: Vec2,
    cam_zoom: f32,
    half_size: Vec2,
    min_node_px: f32,
    max_node_px: f32,
    edge_half_width_px: f32,
) -> [u8; UNIFORM_SIZE] {
    let vals = [
        cam_center.x,
        cam_center.y,
        cam_zoom,
        min_node_px,
        half_size.x.max(1.0),
        half_size.y.max(1.0),
        max_node_px,
        edge_half_width_px,
    ];
    let mut out = [0u8; UNIFORM_SIZE];
    for (i, v) in vals.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&v.to_ne_bytes());
    }
    out
}

pub struct GraphGpuResources {
    edge_pipeline: wgpu::RenderPipeline,
    node_pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    edge_buffer: Option<wgpu::Buffer>,
    edge_capacity: usize,
    edge_instance_count: u32,
    node_buffer: Option<wgpu::Buffer>,
    node_capacity: usize,
    node_instance_count: u32,
    uploaded_version: u64,
}

pub fn init_wgpu_renderer(render_state: &RenderState) {
    let device = &render_state.device;
    let format = render_state.target_format;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("graph_viewer_shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(GRAPH_WGSL)),
    });

    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("graph_viewer_camera_uniform"),
        size: UNIFORM_SIZE as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("graph_viewer_bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(UNIFORM_SIZE as u64),
            },
            count: None,
        }],
    });

    let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("graph_viewer_bg"),
        layout: &bind_group_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buffer.as_entire_binding(),
        }],
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("graph_viewer_pipeline_layout"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let blend = Some(wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    });

    let edge_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("graph_viewer_edge_pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_edge"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: EDGE_INSTANCE_STRIDE as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4],
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_edge"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });

    let node_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("graph_viewer_node_pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_node"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: NODE_INSTANCE_STRIDE as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32, 2 => Float32x4],
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_node"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });

    render_state
        .renderer
        .write()
        .callback_resources
        .insert(GraphGpuResources {
            edge_pipeline,
            node_pipeline,
            uniform_buffer,
            uniform_bind_group,
            edge_buffer: None,
            edge_capacity: 0,
            edge_instance_count: 0,
            node_buffer: None,
            node_capacity: 0,
            node_instance_count: 0,
            uploaded_version: 0,
        });
}

struct GraphPaintCallback {
    cam_center: Vec2,
    cam_zoom: f32,
    half_size: Vec2,
    min_node_px: f32,
    max_node_px: f32,
    edge_half_width_px: f32,
    payload: Option<Arc<GraphGpuPayload>>,
}

impl CallbackTrait for GraphPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = callback_resources.get_mut::<GraphGpuResources>() else {
            return Vec::new();
        };

        let ubytes = uniform_bytes(
            self.cam_center,
            self.cam_zoom,
            self.half_size,
            self.min_node_px,
            self.max_node_px,
            self.edge_half_width_px,
        );
        queue.write_buffer(&res.uniform_buffer, 0, &ubytes);

        if let Some(payload) = &self.payload {
            if payload.version != res.uploaded_version {
                res.uploaded_version = payload.version;
                res.edge_instance_count = payload.edge_instance_count;
                res.node_instance_count = payload.node_instance_count;

                if !payload.edge_instance_bytes.is_empty() {
                    let needed = payload.edge_instance_bytes.len();
                    if needed > res.edge_capacity {
                        let cap = needed.next_power_of_two().max(4096);
                        res.edge_buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("graph_viewer_edges_ib"),
                            size: cap as u64,
                            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        }));
                        res.edge_capacity = cap;
                    }
                    if let Some(buf) = &res.edge_buffer {
                        queue.write_buffer(buf, 0, &payload.edge_instance_bytes);
                    }
                }

                if !payload.node_instance_bytes.is_empty() {
                    let needed = payload.node_instance_bytes.len();
                    if needed > res.node_capacity {
                        let cap = needed.next_power_of_two().max(4096);
                        res.node_buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("graph_viewer_nodes_ib"),
                            size: cap as u64,
                            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        }));
                        res.node_capacity = cap;
                    }
                    if let Some(buf) = &res.node_buffer {
                        queue.write_buffer(buf, 0, &payload.node_instance_bytes);
                    }
                }
            }
        }

        Vec::new()
    }

    fn paint(
        &self,
        _info: eframe::egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let Some(res) = callback_resources.get::<GraphGpuResources>() else {
            return;
        };

        if res.edge_instance_count > 0 {
            if let Some(edge_buf) = &res.edge_buffer {
                render_pass.set_pipeline(&res.edge_pipeline);
                render_pass.set_bind_group(0, &res.uniform_bind_group, &[]);
                render_pass.set_vertex_buffer(0, edge_buf.slice(..));
                render_pass.draw(0..6, 0..res.edge_instance_count);
            }
        }

        if res.node_instance_count > 0 {
            if let Some(node_buf) = &res.node_buffer {
                render_pass.set_pipeline(&res.node_pipeline);
                render_pass.set_bind_group(0, &res.uniform_bind_group, &[]);
                render_pass.set_vertex_buffer(0, node_buf.slice(..));
                render_pass.draw(0..6, 0..res.node_instance_count);
            }
        }
    }
}

pub fn make_paint_callback(
    rect: Rect,
    cam_center: Vec2,
    cam_zoom: f32,
    min_node_px: f32,
    max_node_px: f32,
    edge_half_width_px: f32,
    payload: Option<Arc<GraphGpuPayload>>,
) -> PaintCallback {
    egui_wgpu::Callback::new_paint_callback(
        rect,
        GraphPaintCallback {
            cam_center,
            cam_zoom,
            half_size: rect.size() * 0.5,
            min_node_px,
            max_node_px,
            edge_half_width_px,
            payload,
        },
    )
}
