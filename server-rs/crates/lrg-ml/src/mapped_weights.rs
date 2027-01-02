//! Loads an ONNX model without reading its weights into memory first.
//!
//! The exports are single files with the weights embedded. `commit_from_file`
//! parses such a file into one protobuf message and then copies every weight
//! out of it, so for a moment the process holds the model several times over:
//! 4 GB for the 1.4 GB text tower. ONNX also knows weights that live in another
//! file, named by path, offset and length, and onnxruntime maps those into
//! memory instead of reading them. Nothing says that the other file cannot be
//! the model itself: [`skeleton`] copies the graph without its weights and
//! points each of them at the bytes they already have in the model file.
//!
//! Mapped pages are read on demand and belong to the file, so the operating
//! system can drop them whenever memory is short. The text tower's word table
//! (562 MB, of which a search term needs a handful of rows) never becomes
//! resident at all when the lookup comes before the conversion to fp32 (see
//! [`crate::fp32_graph`]).

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use ort::session::builder::SessionBuilder;
use ort::session::Session;

use crate::fp32_graph::{
    compute_in_fp32, GRAPH_INITIALIZER, MODEL_GRAPH, TENSOR_EXTERNAL_DATA, TENSOR_RAW_DATA,
};
use crate::onnx_wire::{
    invalid, put_bytes, put_number, put_varint, varint, BYTES, FIXED32, FIXED64, VARINT,
};

/// Smaller weights stay in the skeleton: onnxruntime reads shapes and other
/// constants out of them while it builds the graph.
const MIN_MAPPED_BYTES: u64 = 4096;

/// Tells onnxruntime where the weights of a model it gets as bytes are.
const WEIGHTS_FOLDER: &str = "session.model_external_initializers_file_folder_path";

/// Names optimizers a session goes without.
const DISABLED_OPTIMIZERS: &str = "optimization.disable_specified_optimizers";

const TENSOR_DATA_LOCATION: u64 = 14;
const LOCATION_EXTERNAL: u64 = 1;

/// How a graph computes with its mapped weights.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Compute {
    /// As exported.
    AsExported,
    /// In fp32, converting each weight just before its use. See
    /// [`crate::fp32_graph`]. For fp16 exports only.
    Fp32,
}

impl Compute {
    /// What the fp16 image towers use.
    ///
    /// Measured on x86-64, SigLIP2's per photo: 1.22 s instead of 1.49 s, and a
    /// peak of 127 MB next to the mapped weights instead of 1405 MB. The
    /// embeddings move by less than fp16 rounding already costs (cosine to the
    /// PyTorch reference 0.999999), so an existing index stays valid. arm64 has
    /// fp16 kernels of its own and has not been measured, so it keeps them.
    pub(crate) const FP16_PHOTOS: Compute = if cfg!(target_arch = "x86_64") {
        Compute::Fp32
    } else {
        Compute::AsExported
    };
}

/// Builds the session for the model at `path` with its weights mapped.
///
/// Falls back to the graph as exported, then to onnxruntime's own way of
/// reading the file, when that does not work out. The result is the same
/// model, only using it takes more memory, so this is for the log and not for
/// the user.
pub(crate) fn commit(
    mut builder: SessionBuilder,
    path: &Path,
    compute: Compute,
) -> ort::Result<Session> {
    let attempts: &[Compute] = match compute {
        Compute::Fp32 => &[Compute::Fp32, Compute::AsExported],
        Compute::AsExported => &[Compute::AsExported],
    };
    for compute in attempts {
        match commit_mapped(builder.clone(), path, *compute) {
            Ok(session) => return Ok(session),
            Err(e) => log::warn!(
                "Could not map the weights of {}, loading it will take more memory: {e}",
                path.display()
            ),
        }
    }
    builder.commit_from_file(path)
}

fn commit_mapped(
    mut builder: SessionBuilder,
    path: &Path,
    compute: Compute,
) -> Result<Session, String> {
    // Resolved, because onnxruntime refuses weights that a link leads out of
    // the folder it was given.
    let path = plain(path.canonicalize().map_err(|e| e.to_string())?);
    let (Some(folder), Some(name)) = (
        path.parent().and_then(Path::to_str),
        path.file_name().and_then(|n| n.to_str()),
    ) else {
        return Err("the path is not valid Unicode".into());
    };
    let mut graph = skeleton(&path, name).map_err(|e| e.to_string())?;
    if compute == Compute::Fp32 {
        graph = compute_in_fp32(&graph).map_err(|e| e.to_string())?;
        builder = builder
            .with_config_entry(DISABLED_OPTIMIZERS, "ConstantFolding")
            .map_err(|e| e.to_string())?;
    }
    builder
        .with_config_entry(WEIGHTS_FOLDER, folder)
        .map_err(|e| e.to_string())?
        .commit_from_memory(&graph)
        .map_err(|e| e.to_string())
}

/// Windows resolves a path to its `\\?\` form, which onnxruntime's own path
/// handling does not need to cope with.
fn plain(path: std::path::PathBuf) -> std::path::PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC") => rest.into(),
        _ => path,
    }
}

/// The model file's bytes with every large weight replaced by a reference to
/// its place in the file, which is called `name`.
fn skeleton(path: &Path, name: &str) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let end = file.metadata()?.len();
    let mut reader = Reader {
        inner: BufReader::new(file),
        at: 0,
    };
    let mut model = Vec::new();
    reader.message(end, &mut model, &mut |reader, field, end, out| {
        if field != MODEL_GRAPH {
            return Ok(false);
        }
        let mut graph = Vec::new();
        reader.message(end, &mut graph, &mut |reader, field, end, out| {
            if field != GRAPH_INITIALIZER {
                return Ok(false);
            }
            let tensor = tensor(reader, end, name)?;
            put_bytes(out, GRAPH_INITIALIZER, &tensor);
            Ok(true)
        })?;
        put_bytes(out, MODEL_GRAPH, &graph);
        Ok(true)
    })?;
    Ok(model)
}

fn tensor(reader: &mut Reader, end: u64, name: &str) -> io::Result<Vec<u8>> {
    let mut weights = None;
    let mut tensor = Vec::new();
    reader.message(end, &mut tensor, &mut |reader, field, end, _| {
        let length = end - reader.at;
        if field != TENSOR_RAW_DATA || length < MIN_MAPPED_BYTES {
            return Ok(false);
        }
        weights = Some((reader.at, length));
        reader.skip_to(end)?;
        Ok(true)
    })?;
    if let Some((offset, length)) = weights {
        for (key, value) in [
            ("location", name.to_string()),
            ("offset", offset.to_string()),
            ("length", length.to_string()),
        ] {
            let mut entry = Vec::new();
            put_bytes(&mut entry, 1, key.as_bytes());
            put_bytes(&mut entry, 2, value.as_bytes());
            put_bytes(&mut tensor, TENSOR_EXTERNAL_DATA, &entry);
        }
        put_number(&mut tensor, TENSOR_DATA_LOCATION, LOCATION_EXTERNAL);
    }
    Ok(tensor)
}

struct Reader {
    inner: BufReader<File>,
    at: u64,
}

/// Gets a length-delimited field (its number and where it ends) and returns
/// whether it consumed it and wrote what should stand in its place.
type Replace<'a> = dyn FnMut(&mut Reader, u64, u64, &mut Vec<u8>) -> io::Result<bool> + 'a;

impl Reader {
    /// Copies the message that ends at `end` to `out`, field by field.
    fn message(&mut self, end: u64, out: &mut Vec<u8>, replace: &mut Replace) -> io::Result<()> {
        while self.at < end {
            let tag = self.varint()?;
            match tag & 7 {
                VARINT => {
                    put_varint(out, tag);
                    put_varint(out, self.varint()?);
                }
                FIXED64 => {
                    put_varint(out, tag);
                    self.copy(8, out)?;
                }
                FIXED32 => {
                    put_varint(out, tag);
                    self.copy(4, out)?;
                }
                BYTES => {
                    let length = self.varint()?;
                    let field_end = self
                        .at
                        .checked_add(length)
                        .filter(|e| *e <= end)
                        .ok_or_else(|| invalid("a field runs past its message"))?;
                    if !replace(self, tag >> 3, field_end, out)? {
                        put_varint(out, tag);
                        put_varint(out, length);
                        self.copy(length, out)?;
                    }
                }
                _ => return Err(invalid("not an ONNX file")),
            }
        }
        if self.at == end {
            Ok(())
        } else {
            Err(invalid("a field runs past its message"))
        }
    }

    fn varint(&mut self) -> io::Result<u64> {
        varint(self)
    }

    fn copy(&mut self, length: u64, out: &mut Vec<u8>) -> io::Result<()> {
        let copied = self.by_ref().take(length).read_to_end(out)? as u64;
        if copied == length {
            Ok(())
        } else {
            Err(io::ErrorKind::UnexpectedEof.into())
        }
    }

    fn skip_to(&mut self, end: u64) -> io::Result<()> {
        self.at = self.inner.seek(SeekFrom::Start(end))?;
        Ok(())
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.at += read as u64;
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(fields: &[(u64, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (field, bytes) in fields {
            put_bytes(&mut out, *field, bytes);
        }
        out
    }

    /// An `x + w` model with `w` embedded, `len` floats long.
    fn add_model(len: usize) -> (Vec<u8>, Vec<u8>) {
        let raw: Vec<u8> = (0..len).flat_map(|i| (i as f32).to_le_bytes()).collect();
        let mut dims = Vec::new();
        put_varint(&mut dims, len as u64);
        let mut weight = message(&[(1, &dims), (8, b"w"), (TENSOR_RAW_DATA, &raw)]);
        weight.extend([2 << 3, 1]); // data_type FLOAT
        let value = |name: &[u8]| {
            let mut dim = vec![1 << 3];
            dim.extend(&dims);
            let mut tensor = vec![1 << 3, 1]; // elem_type FLOAT
            tensor.extend(message(&[(2, &message(&[(1, &dim)]))]));
            message(&[(1, name), (2, &message(&[(1, &tensor)]))])
        };
        let node = message(&[(1, b"x"), (1, b"w"), (2, b"y"), (4, b"Add")]);
        let graph = message(&[
            (1, &node),
            (2, b"g"),
            (GRAPH_INITIALIZER, &weight),
            (11, &value(b"x")),
            (12, &value(b"y")),
        ]);
        let mut model = vec![1 << 3, 8]; // ir_version
        model.extend(message(&[(MODEL_GRAPH, &graph), (8, &[2 << 3, 18])]));
        (model, raw)
    }

    fn write(model: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("add.onnx");
        std::fs::write(&path, model).unwrap();
        (dir, path)
    }

    #[test]
    fn a_model_with_mapped_weights_computes_the_same() {
        crate::disable_onnxruntime_telemetry();
        let (model, raw) = add_model(5000);
        let (_dir, path) = write(&model);

        let graph = skeleton(&path, "add.onnx").unwrap();
        assert!(graph.len() < 300, "the weight is gone: {}", graph.len());
        let at = model.windows(raw.len()).position(|w| w == raw).unwrap();
        let offset = message(&[(1, b"offset"), (2, at.to_string().as_bytes())]);
        assert!(graph.windows(offset.len()).any(|w| w == offset));

        // `commit_mapped`, not `commit`: the fallback would hide a failure.
        let mut session = commit_mapped(
            crate::session_builder().unwrap(),
            &path,
            Compute::AsExported,
        )
        .unwrap();
        let x = ort::value::Tensor::from_array(([5000usize], vec![1f32; 5000])).unwrap();
        let out = session.run(ort::inputs!["x" => x]).unwrap();
        let (_, y) = out[0].try_extract_tensor::<f32>().unwrap();
        assert!(y.iter().enumerate().all(|(i, y)| *y == i as f32 + 1.0));
    }

    /// Looks up rows of an fp16 table, adds an fp16 weight and a small fp16
    /// constant, and returns fp32, like the text tower does.
    #[test]
    fn an_fp16_model_computes_the_same_in_fp32() {
        use crate::onnx_wire::fields;
        use half::f16;

        const WIDTH: usize = 2500;
        let weight = |name: &[u8], dims: &[usize], value: &dyn Fn(usize) -> f32| {
            let mut out = Vec::new();
            for dim in dims {
                put_number(&mut out, 1, *dim as u64);
            }
            put_number(&mut out, 2, 10); // data_type FLOAT16
            put_bytes(&mut out, 8, name);
            let raw: Vec<u8> = (0..dims.iter().product())
                .flat_map(|i| f16::from_f32(value(i)).to_le_bytes())
                .collect();
            put_bytes(&mut out, TENSOR_RAW_DATA, &raw);
            out
        };
        let node = |inputs: [&[u8]; 2], output: &[u8], op: &[u8]| {
            message(&[(1, inputs[0]), (1, inputs[1]), (2, output), (4, op)])
        };
        let value = |name: &[u8], kind: u64, dims: &[usize]| {
            let mut shape = Vec::new();
            for dim in dims {
                let mut size = Vec::new();
                put_number(&mut size, 1, *dim as u64);
                put_bytes(&mut shape, 1, &size);
            }
            let mut tensor = Vec::new();
            put_number(&mut tensor, 1, kind);
            put_bytes(&mut tensor, 2, &shape);
            message(&[(1, name), (2, &message(&[(1, &tensor)]))])
        };
        let mut to = message(&[(1, b"to")]);
        put_number(&mut to, 3, 1);
        put_number(&mut to, 20, 2);
        let graph = message(&[
            (1, &node([b"table", b"ids"], b"rows", b"Gather")),
            (1, &node([b"rows", b"bias"], b"sum", b"Add")),
            (1, &node([b"sum", b"small"], b"total", b"Add")),
            (
                1,
                &message(&[(1, b"total"), (2, b"y"), (4, b"Cast"), (5, &to)]),
            ),
            (2, b"g"),
            (5, &weight(b"table", &[4, WIDTH], &|i| (i / WIDTH) as f32)),
            (5, &weight(b"bias", &[WIDTH], &|i| i as f32 / 4096.0)),
            (5, &weight(b"small", &[1], &|_| 0.5)),
            (11, &value(b"ids", 7, &[2])),
            (12, &value(b"y", 1, &[2, WIDTH])),
        ]);
        let mut model = vec![1 << 3, 8]; // ir_version
        model.extend(message(&[(MODEL_GRAPH, &graph), (8, &[2 << 3, 18])]));
        let (_dir, path) = write(&model);

        // The weight is converted first in the list, the table after its lookup.
        let rewritten = compute_in_fp32(&skeleton(&path, "add.onnx").unwrap()).unwrap();
        let graph = fields(&rewritten).unwrap()[1].bytes().unwrap();
        let ops: Vec<&[u8]> = fields(graph)
            .unwrap()
            .iter()
            .filter(|f| f.number == 1)
            .map(|f| fields(f.bytes().unwrap()).unwrap())
            .map(|node| {
                node.iter()
                    .find(|f| f.number == 4)
                    .unwrap()
                    .bytes()
                    .unwrap()
            })
            .collect();
        let expected: [&[u8]; 6] = [b"Cast", b"Gather", b"Cast", b"Add", b"Add", b"Cast"];
        assert_eq!(ops, expected);

        crate::disable_onnxruntime_telemetry();
        for compute in [Compute::AsExported, Compute::Fp32] {
            let mut session =
                commit_mapped(crate::session_builder().unwrap(), &path, compute).unwrap();
            let ids = ort::value::Tensor::from_array(([2usize], vec![3i64, 1])).unwrap();
            let out = session.run(ort::inputs!["ids" => ids]).unwrap();
            let (_, y) = out[0].try_extract_tensor::<f32>().unwrap();
            for (i, y) in y.iter().enumerate() {
                let row = if i < WIDTH { 3.0 } else { 1.0 };
                let want = row + (i % WIDTH) as f32 / 4096.0 + 0.5;
                assert!((y - want).abs() < 0.005, "{i}: {y} instead of {want}");
            }
        }
    }

    #[test]
    fn small_weights_stay_where_they_are() {
        let (model, _) = add_model(10);
        let (_dir, path) = write(&model);
        assert_eq!(skeleton(&path, "add.onnx").unwrap(), model);
    }

    #[test]
    fn a_damaged_file_is_an_error() {
        let (model, _) = add_model(5000);
        let (_dir, path) = write(&model[..model.len() / 2]);
        assert!(skeleton(&path, "add.onnx").is_err());
        assert!(commit(crate::session_builder().unwrap(), &path, Compute::Fp32).is_err());
    }
}
