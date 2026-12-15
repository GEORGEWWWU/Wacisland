use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/wacisland.ico");
    println!("cargo:rerun-if-changed=assets/interface/LICENSE");
    println!("cargo:rerun-if-changed=assets/interface");
    println!("cargo:rerun-if-changed=src/gfx/liquid_glass.hlsl");
    println!("cargo:rerun-if-changed=src/gfx/toast_comet.hlsl");
    println!("cargo:rerun-if-changed=src/weather_vfx/weather_vfx.hlsl");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output directory"));
    prepare_interface_icons(&out_dir);
    compile_hlsl_shader(
        Path::new("src/gfx/liquid_glass.hlsl"),
        "vs_glass",
        "vs_5_0",
        &out_dir.join("liquid_glass_vs.cso"),
    );
    compile_hlsl_shader(
        Path::new("src/gfx/liquid_glass.hlsl"),
        "fs_glass",
        "ps_5_0",
        &out_dir.join("liquid_glass_ps.cso"),
    );
    compile_hlsl_shader(
        Path::new("src/gfx/toast_comet.hlsl"),
        "vs_comet",
        "vs_5_0",
        &out_dir.join("toast_comet_vs.cso"),
    );
    compile_hlsl_shader(
        Path::new("src/gfx/toast_comet.hlsl"),
        "fs_comet",
        "ps_5_0",
        &out_dir.join("toast_comet_ps.cso"),
    );
    compile_hlsl_shader(
        Path::new("src/weather_vfx/weather_vfx.hlsl"),
        "vs_weather",
        "vs_5_0",
        &out_dir.join("weather_vfx_vs.cso"),
    );
    for (entry, out_name) in [
        ("ps_clear", "weather_vfx_ps_clear.cso"),
        ("ps_clouds", "weather_vfx_ps_clouds.cso"),
        ("ps_windy", "weather_vfx_ps_windy.cso"),
        ("ps_rain", "weather_vfx_ps_rain.cso"),
        ("ps_hail", "weather_vfx_ps_hail.cso"),
        ("ps_snow", "weather_vfx_ps_snow.cso"),
        ("ps_atmos", "weather_vfx_ps_atmos.cso"),
    ] {
        compile_hlsl_shader(
            Path::new("src/weather_vfx/weather_vfx.hlsl"),
            entry,
            "ps_5_0",
            &out_dir.join(out_name),
        );
    }
    let [major, minor, patch] = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    ]
    .map(|part| part.parse::<u16>().expect("Windows version components must fit in 16 bits"));
    let version = env!("CARGO_PKG_VERSION");
    fs::write(
        out_dir.join("wacisland-version.h"),
        format!("#define WACISLAND_VERSION {major},{minor},{patch},0\n#define WACISLAND_VERSION_TEXT \"{version}\"\n"),
    )
    .expect("failed to generate Windows version header");

    embed_resource::compile("app.rc", embed_resource::ParamsIncludeDirs([out_dir]))
        .manifest_required()
        .expect("failed to compile Windows resources");
}

#[repr(C)]
struct D3DBlobVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut D3DBlob) -> u32,
    get_buffer_pointer: unsafe extern "system" fn(*mut D3DBlob) -> *const core::ffi::c_void,
    get_buffer_size: unsafe extern "system" fn(*mut D3DBlob) -> usize,
}

#[repr(C)]
struct D3DBlob {
    vtbl: *const D3DBlobVtbl,
}

#[link(name = "d3dcompiler")]
extern "system" {
    fn D3DCompile(
        p_src_data: *const core::ffi::c_void,
        src_data_size: usize,
        p_source_name: *const u8,
        p_defines: *const core::ffi::c_void,
        p_include: *const core::ffi::c_void,
        p_entrypoint: *const u8,
        p_target: *const u8,
        flags1: u32,
        flags2: u32,
        pp_code: *mut *mut D3DBlob,
        pp_error_msgs: *mut *mut D3DBlob,
    ) -> i32;
}

fn compile_hlsl_shader(src_path: &Path, entry: &str, target: &str, out_path: &Path) {
    let source = fs::read(src_path).expect("failed to read HLSL shader source");
    let src_name = format!("{}\0", src_path.display());
    let entry_c = format!("{entry}\0");
    let target_c = format!("{target}\0");
    let mut code: *mut D3DBlob = core::ptr::null_mut();
    let mut errors: *mut D3DBlob = core::ptr::null_mut();
    // D3DCOMPILE_OPTIMIZATION_LEVEL3 = 1 << 15
    const D3DCOMPILE_OPT3: u32 = 1 << 15;
    let hr = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            src_name.as_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            entry_c.as_ptr(),
            target_c.as_ptr(),
            D3DCOMPILE_OPT3,
            0,
            &mut code,
            &mut errors,
        )
    };
    if hr < 0 {
        let msg = if !errors.is_null() {
            unsafe {
                let ptr = ((*(*errors).vtbl).get_buffer_pointer)(errors).cast::<u8>();
                let len = ((*(*errors).vtbl).get_buffer_size)(errors);
                let text = String::from_utf8_lossy(core::slice::from_raw_parts(ptr, len)).into_owned();
                ((*(*errors).vtbl).release)(errors);
                text
            }
        } else {
            format!("HRESULT 0x{:08X}", hr as u32)
        };
        if !code.is_null() {
            unsafe {
                ((*(*code).vtbl).release)(code);
            }
        }
        panic!("HLSL compile failed for {entry} ({target}): {msg}");
    }
    if !errors.is_null() {
        unsafe {
            ((*(*errors).vtbl).release)(errors);
        }
    }
    assert!(!code.is_null(), "D3DCompile succeeded without bytecode blob");
    let bytes = unsafe {
        let ptr = ((*(*code).vtbl).get_buffer_pointer)(code).cast::<u8>();
        let len = ((*(*code).vtbl).get_buffer_size)(code);
        let slice = core::slice::from_raw_parts(ptr, len).to_vec();
        ((*(*code).vtbl).release)(code);
        slice
    };
    fs::write(out_path, bytes).expect("failed to write compiled shader .cso");
}

// Keep source SVGs standalone. Embed their identical root just once in the EXE.
fn prepare_interface_icons(out: &Path) {
    let dest = out.join("interface-icons");
    fs::create_dir_all(&dest).expect("icon output directory");
    let mut root: Option<String> = None;
    let mut cases = String::from("[\n");
    for entry in fs::read_dir("assets/interface").expect("interface icons") {
        let path = entry.expect("icon entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("svg") { continue; }
        let xml = fs::read_to_string(&path).expect("read icon SVG");
        let xml = xml.trim_end();
        let split = xml.find('>').expect("SVG root") + 1;
        let header = &xml[..split];
        assert!(header.starts_with("<svg "), "unexpected SVG header: {}", path.display());
        if let Some(ref common) = root { assert_eq!(common, header, "icon root changed: {}", path.display()); }
        else { root = Some(header.to_string()); }
        let body = xml[split..].strip_suffix("</svg>").expect("SVG closing tag");
        let output = dest.join(path.file_name().unwrap());
        fs::write(&output, body).expect("write icon body");
        cases.push_str(&format!("(include_str!({:?}), include_str!({:?})),\n",
            fs::canonicalize(&path).unwrap().to_string_lossy(), output.to_string_lossy()));
    }
    cases.push(']');
    fs::write(dest.join("root.txt"), root.expect("no icons")).expect("write common SVG root");
    fs::write(dest.join("roundtrip.rs"), cases).expect("write icon regression inputs");
}
