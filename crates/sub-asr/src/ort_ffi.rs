//! Minimal dynamic ONNX Runtime C-API bindings (API version 17, verified slot indices
//! against `microsoft/onnxruntime` v1.17.3 `onnxruntime_c_api.h`). Zero `dlltool`/C deps.

#![allow(non_camel_case_types, dead_code)]

use crate::dynlib::{open_dynlib, DynLib};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr;

const ORT_API_VERSION: u32 = 17;
const ORT_LOGGING_LEVEL_ERROR: c_int = 3;
const ORT_ENABLE_ALL: c_int = 99;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: c_int = 1;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64: c_int = 7;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL: c_int = 9;

pub enum OrtTensorInput<'a> {
    F32(&'a str, &'a [i64], &'a [f32]),
    I64(&'a str, &'a [i64], &'a [i64]),
    Bool(&'a str, &'a [i64], &'a [u8]),
}
const ORT_ARENA_ALLOCATOR: c_int = 1;
const ORT_MEM_TYPE_DEFAULT: c_int = 0;

#[repr(C)]
struct OrtApiBase {
    get_api: unsafe extern "system" fn(version: u32) -> *const *const c_void,
    get_version_string: unsafe extern "system" fn() -> *const c_char,
}

type FnOrtGetApiBase = unsafe extern "system" fn() -> *const OrtApiBase;

type FnGetErrorMessage = unsafe extern "system" fn(*const c_void) -> *const c_char;
type FnCreateEnv = unsafe extern "system" fn(c_int, *const c_char, *mut *mut c_void) -> *mut c_void;
#[cfg(windows)]
type FnCreateSession = unsafe extern "system" fn(
    *const c_void,
    *const u16,
    *const c_void,
    *mut *mut c_void,
) -> *mut c_void;
#[cfg(not(windows))]
type FnCreateSession = unsafe extern "system" fn(
    *const c_void,
    *const c_char,
    *const c_void,
    *mut *mut c_void,
) -> *mut c_void;
type FnRun = unsafe extern "system" fn(
    *mut c_void,
    *const c_void,
    *const *const c_char,
    *const *const c_void,
    usize,
    *const *const c_char,
    usize,
    *mut *mut c_void,
) -> *mut c_void;
type FnCreateSessionOptions = unsafe extern "system" fn(*mut *mut c_void) -> *mut c_void;
type FnSetLogSeverity = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type FnSetGraphOptLevel = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type FnSetIntraOpThreads = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type FnCreateTensorWithData = unsafe extern "system" fn(
    *const c_void,
    *mut c_void,
    usize,
    *const i64,
    usize,
    c_int,
    *mut *mut c_void,
) -> *mut c_void;
type FnGetTensorMutableData =
    unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> *mut c_void;
type FnGetDimensionsCount = unsafe extern "system" fn(*const c_void, *mut usize) -> *mut c_void;
type FnGetDimensions =
    unsafe extern "system" fn(*const c_void, *mut i64, usize) -> *mut c_void;
type FnGetShapeElemCount = unsafe extern "system" fn(*const c_void, *mut usize) -> *mut c_void;
type FnGetTensorTypeAndShape =
    unsafe extern "system" fn(*const c_void, *mut *mut c_void) -> *mut c_void;
type FnCreateCpuMemoryInfo =
    unsafe extern "system" fn(c_int, c_int, *mut *mut c_void) -> *mut c_void;
type FnReleasePtr = unsafe extern "system" fn(*mut c_void);

unsafe fn slot<T: Copy>(table: *const *const c_void, idx: usize) -> Result<T, String> {
    let p = *table.add(idx);
    if p.is_null() {
        return Err(format!("OrtApi slot {} is NULL", idx));
    }
    Ok(std::mem::transmute_copy::<*const c_void, T>(&p))
}

pub struct OrtApi {
    _lib: DynLib,
    get_error_message: FnGetErrorMessage,
    create_env: FnCreateEnv,
    create_session: FnCreateSession,
    run: FnRun,
    create_session_options: FnCreateSessionOptions,
    set_log_severity: FnSetLogSeverity,
    set_graph_opt_level: FnSetGraphOptLevel,
    set_intra_op_threads: FnSetIntraOpThreads,
    create_tensor_with_data: FnCreateTensorWithData,
    get_tensor_mutable_data: FnGetTensorMutableData,
    get_dimensions_count: FnGetDimensionsCount,
    get_dimensions: FnGetDimensions,
    get_shape_elem_count: FnGetShapeElemCount,
    get_tensor_type_and_shape: FnGetTensorTypeAndShape,
    create_cpu_memory_info: FnCreateCpuMemoryInfo,
    release_env: FnReleasePtr,
    release_status: FnReleasePtr,
    release_memory_info: FnReleasePtr,
    release_session: FnReleasePtr,
    release_value: FnReleasePtr,
    release_tensor_info: FnReleasePtr,
    release_session_options: FnReleasePtr,
    pub version: String,
}

unsafe impl Send for OrtApi {}
unsafe impl Sync for OrtApi {}

impl OrtApi {
    pub fn load(dll_path: &Path) -> Result<Self, String> {
        let lib = open_dynlib(dll_path)?;
        let get_base: FnOrtGetApiBase = unsafe { lib.get_symbol(b"OrtGetApiBase\0")? };
        let base_ptr = unsafe { get_base() };
        if base_ptr.is_null() {
            return Err("OrtGetApiBase returned NULL".to_string());
        }
        let base = unsafe { &*base_ptr };
        let ver_ptr = unsafe { (base.get_version_string)() };
        let version = if ver_ptr.is_null() {
            "unknown".to_string()
        } else {
            unsafe { CStr::from_ptr(ver_ptr) }
                .to_string_lossy()
                .into_owned()
        };

        let table = unsafe { (base.get_api)(ORT_API_VERSION) };
        if table.is_null() {
            return Err(format!(
                "OrtApiBase::GetApi({}) returned NULL (ort={})",
                ORT_API_VERSION, version
            ));
        }

        unsafe {
            Ok(Self {
                _lib: lib,
                get_error_message: slot(table, 2)?,
                create_env: slot(table, 3)?,
                create_session: slot(table, 7)?,
                run: slot(table, 9)?,
                create_session_options: slot(table, 10)?,
                set_log_severity: slot(table, 22)?,
                set_graph_opt_level: slot(table, 23)?,
                set_intra_op_threads: slot(table, 24)?,
                create_tensor_with_data: slot(table, 49)?,
                get_tensor_mutable_data: slot(table, 51)?,
                get_dimensions_count: slot(table, 61)?,
                get_dimensions: slot(table, 62)?,
                get_shape_elem_count: slot(table, 64)?,
                get_tensor_type_and_shape: slot(table, 65)?,
                create_cpu_memory_info: slot(table, 69)?,
                release_env: slot(table, 92)?,
                release_status: slot(table, 93)?,
                release_memory_info: slot(table, 94)?,
                release_session: slot(table, 95)?,
                release_value: slot(table, 96)?,
                release_tensor_info: slot(table, 99)?,
                release_session_options: slot(table, 100)?,
                version,
            })
        }
    }

    unsafe fn check(&self, status: *mut c_void, ctx: &str) -> Result<(), String> {
        if status.is_null() {
            return Ok(());
        }
        let msg_ptr = (self.get_error_message)(status);
        let msg = if msg_ptr.is_null() {
            "unknown ORT error".to_string()
        } else {
            CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
        };
        (self.release_status)(status);
        Err(format!("ORT {} failed: {}", ctx, msg))
    }
}

pub struct OrtRuntime {
    api: OrtApi,
    env: *mut c_void,
    mem_info: *mut c_void,
}

unsafe impl Send for OrtRuntime {}
unsafe impl Sync for OrtRuntime {}

impl OrtRuntime {
    pub fn new(dll_path: &Path) -> Result<Self, String> {
        let api = OrtApi::load(dll_path)?;
        let log_id = CString::new("LiveSub").unwrap();
        let mut env: *mut c_void = ptr::null_mut();
        unsafe {
            let st = (api.create_env)(ORT_LOGGING_LEVEL_ERROR, log_id.as_ptr(), &mut env);
            api.check(st, "CreateEnv")?;
        }
        let mut mem_info: *mut c_void = ptr::null_mut();
        unsafe {
            let st = (api.create_cpu_memory_info)(
                ORT_ARENA_ALLOCATOR,
                ORT_MEM_TYPE_DEFAULT,
                &mut mem_info,
            );
            if let Err(e) = api.check(st, "CreateCpuMemoryInfo") {
                (api.release_env)(env);
                return Err(e);
            }
        }
        Ok(Self { api, env, mem_info })
    }

    pub fn version(&self) -> &str {
        &self.api.version
    }

    pub fn load_session(&self, model_path: &Path, num_threads: i32) -> Result<OrtSession, String> {
        if !model_path.exists() {
            return Err(format!("ONNX model not found: {}", model_path.display()));
        }
        let mut opts: *mut c_void = ptr::null_mut();
        let mut session: *mut c_void = ptr::null_mut();
        unsafe {
            self.api
                .check((self.api.create_session_options)(&mut opts), "CreateSessionOptions")?;
            let _ = self
                .api
                .check((self.api.set_log_severity)(opts, ORT_LOGGING_LEVEL_ERROR), "SetLogSeverity");
            let _ = self
                .api
                .check((self.api.set_graph_opt_level)(opts, ORT_ENABLE_ALL), "SetGraphOptLevel");
            let _ = self.api.check(
                (self.api.set_intra_op_threads)(opts, num_threads.clamp(1, 8)),
                "SetIntraOpNumThreads",
            );

            #[cfg(windows)]
            let res = {
                use std::os::windows::ffi::OsStrExt;
                let wide: Vec<u16> = model_path
                    .as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                let st = (self.api.create_session)(self.env, wide.as_ptr(), opts, &mut session);
                self.api.check(st, &format!("CreateSession({})", model_path.display()))
            };

            #[cfg(not(windows))]
            let res = {
                let c_path = CString::new(model_path.to_string_lossy().as_bytes())
                    .map_err(|_| "model path contains NUL".to_string())?;
                let st = (self.api.create_session)(self.env, c_path.as_ptr(), opts, &mut session);
                self.api.check(st, &format!("CreateSession({})", model_path.display()))
            };

            (self.api.release_session_options)(opts);
            res?;
        }
        Ok(OrtSession { ptr: session })
    }

    pub fn run_f32(
        &self,
        session: &OrtSession,
        inputs: &[(&str, &[i64], &[f32])],
        output_name: &str,
    ) -> Result<(Vec<i64>, Vec<f32>), String> {
        let mut c_in_names: Vec<CString> = Vec::with_capacity(inputs.len());
        let mut in_name_ptrs: Vec<*const c_char> = Vec::with_capacity(inputs.len());
        let mut in_values: Vec<*mut c_void> = Vec::with_capacity(inputs.len());

        let cleanup_inputs = |vals: &[*mut c_void]| unsafe {
            for &v in vals {
                if !v.is_null() {
                    (self.api.release_value)(v);
                }
            }
        };

        for (name, shape, data) in inputs {
            let cname = CString::new(*name).map_err(|_| format!("invalid input name {}", name))?;
            let mut val: *mut c_void = ptr::null_mut();
            let byte_len = std::mem::size_of_val(*data);
            unsafe {
                let st = (self.api.create_tensor_with_data)(
                    self.mem_info,
                    data.as_ptr() as *mut c_void,
                    byte_len,
                    shape.as_ptr(),
                    shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut val,
                );
                if let Err(e) = self.api.check(st, "CreateTensorWithDataAsOrtValue") {
                    cleanup_inputs(&in_values);
                    return Err(e);
                }
            }
            in_name_ptrs.push(cname.as_ptr());
            c_in_names.push(cname);
            in_values.push(val);
        }

        let c_out_name =
            CString::new(output_name).map_err(|_| format!("invalid output name {}", output_name))?;
        let out_name_ptrs = [c_out_name.as_ptr()];
        let mut out_values: [*mut c_void; 1] = [ptr::null_mut()];

        let run_res = unsafe {
            let st = (self.api.run)(
                session.ptr,
                ptr::null(),
                in_name_ptrs.as_ptr(),
                in_values.as_ptr() as *const *const c_void,
                in_values.len(),
                out_name_ptrs.as_ptr(),
                1,
                out_values.as_mut_ptr(),
            );
            self.api.check(st, "Run")
        };

        cleanup_inputs(&in_values);
        run_res?;

        let out_val = out_values[0];
        if out_val.is_null() {
            return Err("ORT Run returned NULL output tensor".to_string());
        }

        let extract = unsafe {
            let mut info: *mut c_void = ptr::null_mut();
            self.api
                .check((self.api.get_tensor_type_and_shape)(out_val, &mut info), "GetTensorTypeAndShape")?;

            let mut ndims: usize = 0;
            let st_nd = (self.api.get_dimensions_count)(info, &mut ndims);
            if let Err(e) = self.api.check(st_nd, "GetDimensionsCount") {
                (self.api.release_tensor_info)(info);
                return Err(e);
            }
            let mut dims = vec![0i64; ndims];
            let st_d = (self.api.get_dimensions)(info, dims.as_mut_ptr(), ndims);
            if let Err(e) = self.api.check(st_d, "GetDimensions") {
                (self.api.release_tensor_info)(info);
                return Err(e);
            }
            let mut count: usize = 0;
            let st_c = (self.api.get_shape_elem_count)(info, &mut count);
            (self.api.release_tensor_info)(info);
            self.api.check(st_c, "GetTensorShapeElementCount")?;

            let mut data_ptr: *mut c_void = ptr::null_mut();
            self.api
                .check((self.api.get_tensor_mutable_data)(out_val, &mut data_ptr), "GetTensorMutableData")?;
            let slice = std::slice::from_raw_parts(data_ptr as *const f32, count);
            Ok::<(Vec<i64>, Vec<f32>), String>((dims, slice.to_vec()))
        };

        unsafe { (self.api.release_value)(out_val) };
        extract
    }

    /// Specialized Silero VAD v5 single-step inference:
    /// inputs: `input` f32 [1, 576], `state` f32 [2, 1, 128], `sr` i64 [] (scalar).
    /// returns: `(speech_prob, next_state_256)`.
    pub fn run_silero_v5(
        &self,
        session: &OrtSession,
        input_576: &[f32],
        state_256: &[f32],
        sr: i64,
    ) -> Result<(f32, Vec<f32>), String> {
        let in_shape: [i64; 2] = [1, input_576.len() as i64];
        let st_shape: [i64; 3] = [2, 1, 128];
        let sr_shape: [i64; 0] = [];
        let sr_buf: [i64; 1] = [sr];

        let mut val_in: *mut c_void = ptr::null_mut();
        let mut val_st: *mut c_void = ptr::null_mut();
        let mut val_sr: *mut c_void = ptr::null_mut();

        unsafe {
            self.api.check(
                (self.api.create_tensor_with_data)(
                    self.mem_info,
                    input_576.as_ptr() as *mut c_void,
                    std::mem::size_of_val(input_576),
                    in_shape.as_ptr(),
                    in_shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut val_in,
                ),
                "Silero input tensor",
            )?;
            if let Err(e) = self.api.check(
                (self.api.create_tensor_with_data)(
                    self.mem_info,
                    state_256.as_ptr() as *mut c_void,
                    std::mem::size_of_val(state_256),
                    st_shape.as_ptr(),
                    st_shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut val_st,
                ),
                "Silero state tensor",
            ) {
                (self.api.release_value)(val_in);
                return Err(e);
            }
            if let Err(e) = self.api.check(
                (self.api.create_tensor_with_data)(
                    self.mem_info,
                    sr_buf.as_ptr() as *mut c_void,
                    std::mem::size_of_val(&sr_buf),
                    sr_shape.as_ptr(),
                    0,
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                    &mut val_sr,
                ),
                "Silero sr scalar tensor",
            ) {
                (self.api.release_value)(val_in);
                (self.api.release_value)(val_st);
                return Err(e);
            }

            let c_in = CString::new("input").unwrap();
            let c_st = CString::new("state").unwrap();
            let c_sr = CString::new("sr").unwrap();
            let c_out = CString::new("output").unwrap();
            let c_stn = CString::new("stateN").unwrap();

            let in_names = [c_in.as_ptr(), c_st.as_ptr(), c_sr.as_ptr()];
            let in_vals = [
                val_in as *const c_void,
                val_st as *const c_void,
                val_sr as *const c_void,
            ];
            let out_names = [c_out.as_ptr(), c_stn.as_ptr()];
            let mut out_vals: [*mut c_void; 2] = [ptr::null_mut(), ptr::null_mut()];

            let run_st = (self.api.run)(
                session.ptr,
                ptr::null(),
                in_names.as_ptr(),
                in_vals.as_ptr(),
                3,
                out_names.as_ptr(),
                2,
                out_vals.as_mut_ptr(),
            );
            (self.api.release_value)(val_in);
            (self.api.release_value)(val_st);
            (self.api.release_value)(val_sr);

            if let Err(e) = self.api.check(run_st, "Silero Run") {
                for v in out_vals {
                    if !v.is_null() {
                        (self.api.release_value)(v);
                    }
                }
                return Err(e);
            }

            let mut prob_ptr: *mut c_void = ptr::null_mut();
            let mut st_ptr: *mut c_void = ptr::null_mut();
            let r1 = self.api.check(
                (self.api.get_tensor_mutable_data)(out_vals[0], &mut prob_ptr),
                "Silero output data",
            );
            let r2 = self.api.check(
                (self.api.get_tensor_mutable_data)(out_vals[1], &mut st_ptr),
                "Silero stateN data",
            );

            let res = if r1.is_ok() && r2.is_ok() && !prob_ptr.is_null() && !st_ptr.is_null() {
                let prob = *(prob_ptr as *const f32);
                let next_state = std::slice::from_raw_parts(st_ptr as *const f32, 256).to_vec();
                Ok((prob, next_state))
            } else {
                r1.and(r2).map(|_| (0.0, vec![0.0; 256]))
            };

            for v in out_vals {
                if !v.is_null() {
                    (self.api.release_value)(v);
                }
            }
            res
        }
    }

    /// General multi-input, multi-output runner for F32/I64/Bool inputs and F32 outputs.
    pub fn run_typed(
        &self,
        session: &OrtSession,
        inputs: &[OrtTensorInput<'_>],
        output_names: &[&str],
    ) -> Result<Vec<(Vec<i64>, Vec<f32>)>, String> {
        let mut c_in_names: Vec<CString> = Vec::with_capacity(inputs.len());
        let mut in_name_ptrs: Vec<*const c_char> = Vec::with_capacity(inputs.len());
        let mut in_values: Vec<*mut c_void> = Vec::with_capacity(inputs.len());

        let cleanup_vals = |vals: &[*mut c_void]| unsafe {
            for &v in vals {
                if !v.is_null() {
                    (self.api.release_value)(v);
                }
            }
        };

        for inp in inputs {
            let (name, shape, data_ptr, byte_len, dtype) = match inp {
                OrtTensorInput::F32(n, sh, d) => (
                    *n,
                    *sh,
                    d.as_ptr() as *mut c_void,
                    std::mem::size_of_val(*d),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                ),
                OrtTensorInput::I64(n, sh, d) => (
                    *n,
                    *sh,
                    d.as_ptr() as *mut c_void,
                    std::mem::size_of_val(*d),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                ),
                OrtTensorInput::Bool(n, sh, d) => (
                    *n,
                    *sh,
                    d.as_ptr() as *mut c_void,
                    std::mem::size_of_val(*d),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL,
                ),
            };
            let cname = CString::new(name).map_err(|_| format!("invalid input name {}", name))?;
            let mut val: *mut c_void = ptr::null_mut();
            unsafe {
                let st = (self.api.create_tensor_with_data)(
                    self.mem_info,
                    data_ptr,
                    byte_len,
                    shape.as_ptr(),
                    shape.len(),
                    dtype,
                    &mut val,
                );
                if let Err(e) = self.api.check(st, &format!("CreateTensor({})", name)) {
                    cleanup_vals(&in_values);
                    return Err(e);
                }
            }
            in_name_ptrs.push(cname.as_ptr());
            c_in_names.push(cname);
            in_values.push(val);
        }

        let mut c_out_names: Vec<CString> = Vec::with_capacity(output_names.len());
        let mut out_name_ptrs: Vec<*const c_char> = Vec::with_capacity(output_names.len());
        for &on in output_names {
            let co = CString::new(on).map_err(|_| format!("invalid output name {}", on))?;
            out_name_ptrs.push(co.as_ptr());
            c_out_names.push(co);
        }
        let mut out_values: Vec<*mut c_void> = vec![ptr::null_mut(); output_names.len()];

        let run_res = unsafe {
            let st = (self.api.run)(
                session.ptr,
                ptr::null(),
                in_name_ptrs.as_ptr(),
                in_values.as_ptr() as *const *const c_void,
                in_values.len(),
                out_name_ptrs.as_ptr(),
                out_name_ptrs.len(),
                out_values.as_mut_ptr(),
            );
            self.api.check(st, "RunTyped")
        };

        cleanup_vals(&in_values);
        if let Err(e) = run_res {
            cleanup_vals(&out_values);
            return Err(e);
        }

        let mut results = Vec::with_capacity(out_values.len());
        let mut extract_err: Option<String> = None;

        for &out_val in &out_values {
            if out_val.is_null() {
                extract_err = Some("ORT RunTyped returned NULL output tensor".to_string());
                break;
            }
            let one = unsafe {
                let mut info: *mut c_void = ptr::null_mut();
                if let Err(e) = self.api.check(
                    (self.api.get_tensor_type_and_shape)(out_val, &mut info),
                    "GetTensorTypeAndShape",
                ) {
                    Err(e)
                } else {
                    let mut ndims: usize = 0;
                    let r1 = self
                        .api
                        .check((self.api.get_dimensions_count)(info, &mut ndims), "GetDimensionsCount");
                    let mut dims = vec![0i64; ndims];
                    let r2 = if r1.is_ok() {
                        self.api
                            .check((self.api.get_dimensions)(info, dims.as_mut_ptr(), ndims), "GetDimensions")
                    } else {
                        r1
                    };
                    let mut count: usize = 0;
                    let r3 = if r2.is_ok() {
                        self.api
                            .check((self.api.get_shape_elem_count)(info, &mut count), "GetShapeElemCount")
                    } else {
                        r2
                    };
                    (self.api.release_tensor_info)(info);
                    if let Err(e) = r3 {
                        Err(e)
                    } else if count == 0 {
                        Ok((dims, Vec::new()))
                    } else {
                        let mut data_ptr: *mut c_void = ptr::null_mut();
                        if let Err(e) = self.api.check(
                            (self.api.get_tensor_mutable_data)(out_val, &mut data_ptr),
                            "GetTensorMutableData",
                        ) {
                            Err(e)
                        } else {
                            let slice = std::slice::from_raw_parts(data_ptr as *const f32, count);
                            Ok((dims, slice.to_vec()))
                        }
                    }
                }
            };
            match one {
                Ok(pair) => results.push(pair),
                Err(e) => {
                    extract_err = Some(e);
                    break;
                }
            }
        }

        cleanup_vals(&out_values);
        if let Some(e) = extract_err {
            Err(e)
        } else {
            Ok(results)
        }
    }

    pub fn release_session(&self, session: &mut OrtSession) {
        if !session.ptr.is_null() {
            unsafe { (self.api.release_session)(session.ptr) };
            session.ptr = ptr::null_mut();
        }
    }
}

impl Drop for OrtRuntime {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_info.is_null() {
                (self.api.release_memory_info)(self.mem_info);
                self.mem_info = ptr::null_mut();
            }
            if !self.env.is_null() {
                (self.api.release_env)(self.env);
                self.env = ptr::null_mut();
            }
        }
    }
}

pub struct OrtSession {
    ptr: *mut c_void,
}

unsafe impl Send for OrtSession {}
unsafe impl Sync for OrtSession {}
