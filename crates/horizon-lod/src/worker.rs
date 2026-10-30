//! Asynchronous background worker system and priority queue for LOD meshing & downsampling.

use crate::data::LodChunkData;
use crate::mesher::{mesh_chunk_columns, LodMeshBuffers};
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::sync::Arc;
use std::thread;

pub enum LodWorkerTask {
    MeshChunk(Arc<LodChunkData>),
    Shutdown,
}

pub struct LodWorkerResult {
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub mesh: LodMeshBuffers,
}

pub struct LodWorkerPool {
    task_tx: Sender<LodWorkerTask>,
    result_rx: Receiver<LodWorkerResult>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl LodWorkerPool {
    pub fn new(threads: usize) -> Self {
        let (task_tx, task_rx) = unbounded::<LodWorkerTask>();
        let (result_tx, result_rx) = unbounded::<LodWorkerResult>();

        let task_rx = Arc::new(Mutex::new(task_rx));
        let mut handles = Vec::with_capacity(threads);

        for _ in 0..threads {
            let rx = Arc::clone(&task_rx);
            let tx = result_tx.clone();

            let handle = thread::spawn(move || loop {
                let task = {
                    let lock = rx.lock();
                    lock.recv().ok()
                };

                match task {
                    Some(LodWorkerTask::MeshChunk(chunk)) => {
                        let mesh = mesh_chunk_columns(&chunk);
                        let _ = tx.send(LodWorkerResult {
                            chunk_x: chunk.chunk_x,
                            chunk_z: chunk.chunk_z,
                            mesh,
                        });
                    }
                    Some(LodWorkerTask::Shutdown) | None => break,
                }
            });
            handles.push(handle);
        }

        Self {
            task_tx,
            result_rx,
            handles,
        }
    }

    pub fn submit(&self, chunk: Arc<LodChunkData>) {
        let _ = self.task_tx.send(LodWorkerTask::MeshChunk(chunk));
    }

    pub fn try_recv_result(&self) -> Option<LodWorkerResult> {
        self.result_rx.try_recv().ok()
    }
}

impl Drop for LodWorkerPool {
    fn drop(&mut self) {
        for _ in 0..self.handles.len() {
            let _ = self.task_tx.send(LodWorkerTask::Shutdown);
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

