//! Redirected output against real Git.
use git_spawn::redirect::OutputSink;
use git_spawn::{CatFileCommand, CloneCommand, GitCommand, OutputLimits, Repository};
use tokio::io::AsyncWrite;
mod common;

fn binary_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 256) as u8).collect()
}

#[tokio::test]
async fn binary_diff_written_to_a_file_applies_in_another_repository() {
    let (tmp, source) = common::init_repo().await;
    std::fs::write(source.path().join("text"), "one\n").unwrap();
    source.add().path("text").execute().await.unwrap();
    source.commit().message("base").execute().await.unwrap();

    // Clone at the base commit, before the binary change exists.
    let target_path = tmp.path().join("target");
    let mut clone = CloneCommand::new(source.path().to_string_lossy().into_owned());
    // Keep Windows runners (global core.autocrlf=true) from checking the
    // base file out with CRLF, which the LF patch would not apply to.
    clone
        .directory(&target_path)
        .global_args(["-c", "core.autocrlf=false"]);
    let target: Repository = clone.execute().await.unwrap();
    common::configure_identity(&target).await;

    let binary = binary_bytes(64 * 1024);
    std::fs::write(source.path().join("blob.bin"), &binary).unwrap();
    std::fs::write(source.path().join("text"), "one\ntwo\n").unwrap();
    source
        .add()
        .path("blob.bin")
        .path("text")
        .execute()
        .await
        .unwrap();
    source.commit().message("binary").execute().await.unwrap();

    let patch_path = tmp.path().join("change.diff");
    let result = source
        .diff()
        .args(["--binary", "HEAD~1", "HEAD"])
        .execute_redirected(
            OutputSink::File(std::fs::File::create(&patch_path).unwrap()),
            OutputSink::Capture,
        )
        .await
        .unwrap();
    let patch_len = std::fs::metadata(&patch_path).unwrap().len();
    assert!(patch_len > 0);
    assert_eq!(result.stdout_written, Some(patch_len));
    assert!(result.output.stdout.is_empty());

    target.apply().patch(&patch_path).execute().await.unwrap();
    assert_eq!(std::fs::read(target_path.join("blob.bin")).unwrap(), binary);
    assert_eq!(
        std::fs::read_to_string(target_path.join("text")).unwrap(),
        "one\ntwo\n"
    );
}

/// Counts bytes without keeping them.
#[derive(Default)]
struct Counter(u64);

impl AsyncWrite for Counter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.0 += buf.len() as u64;
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// An output far above the capture limit streams through without being
/// retained: a retained byte past the limit would fail the command.
#[tokio::test]
async fn large_blob_streams_past_capture_limit_without_retention() {
    const SIZE: usize = 16 * 1024 * 1024;
    let (tmp, repo) = common::init_repo().await;
    let blob_path = tmp.path().join("large.bin");
    std::fs::write(&blob_path, binary_bytes(SIZE)).unwrap();
    let sha = repo
        .hash_object()
        .write()
        .path(&blob_path)
        .execute()
        .await
        .unwrap();
    let limits = OutputLimits {
        stdout: Some(4096),
        stderr: Some(4096),
    };

    let mut counter = Counter::default();
    let mut command = repo.cat_file(CatFileCommand::type_checked("blob", sha.trim()));
    command.output_limits(limits);
    let result = command
        .execute_redirected(OutputSink::Writer(&mut counter), OutputSink::Capture)
        .await
        .unwrap();
    assert_eq!(counter.0, SIZE as u64);
    assert_eq!(result.stdout_written, Some(SIZE as u64));
    assert!(result.output.stdout.is_empty());

    let out_path = tmp.path().join("copy.bin");
    let result = command
        .execute_redirected(
            OutputSink::File(std::fs::File::create(&out_path).unwrap()),
            OutputSink::Null,
        )
        .await
        .unwrap();
    assert_eq!(result.stdout_written, Some(SIZE as u64));
    assert_eq!(
        std::fs::read(&out_path).unwrap(),
        std::fs::read(&blob_path).unwrap()
    );
}

#[tokio::test]
async fn failing_command_with_redirected_stdout_is_an_error_with_stderr() {
    let (tmp, repo) = common::init_repo().await;
    let out_path = tmp.path().join("out");
    let err = repo
        .cat_file(CatFileCommand::type_checked(
            "blob",
            "0000000000000000000000000000000000000000",
        ))
        .execute_redirected(
            OutputSink::File(std::fs::File::create(&out_path).unwrap()),
            OutputSink::Capture,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, git_spawn::Error::CommandFailed { .. }));
}
