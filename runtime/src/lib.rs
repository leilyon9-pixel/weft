//! Stateless rules. Keep the v1 signature and field layout stable across live updates.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Rules {
    pub column_gap: f32,
    pub row_gap: f32,
    pub clearance: f32,
    pub create_module: u32,
    pub seed_demo_task: u32,
}

#[unsafe(no_mangle)]
pub extern "C" fn pinode_rules_v1(demo: u32, node_count: i64) -> Rules {
    Rules {
        column_gap: 36.0,
        row_gap: 12.0,
        clearance: 10.0,
        create_module: (demo != 0 && node_count == 0) as u32,
        seed_demo_task: (demo != 0 && node_count <= 1) as u32,
    }
}
