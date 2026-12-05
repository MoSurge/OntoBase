#![forbid(unsafe_code)]
use std::{error::Error, path::PathBuf};
use vortex::{
    VortexSessionDefault,
    array::{VortexSessionExecute, stream::ArrayStreamExt},
    file::OpenOptionsSessionExt,
    session::VortexSession,
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn main() -> Result<()> {
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("expected fixture directory")?,
    );
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let session=VortexSession::default();
        let mut context=session.create_execution_ctx();
        for (name,len,fields) in [("telemetry",5,4),("objects",4,17)] {
            let file=session.open_options().open_path(path.join(format!("{name}.vortex"))).await?;
            let array=file.scan()?.into_array_stream()?.read_all().await?;
            assert_eq!(array.len(), len);
            for row in 0..len {
                let value=array.execute_scalar(row,&mut context)?;
                let s=value.as_struct();
                let field=|name:&str|s.field(name).ok_or("missing value");
                assert_eq!(s.names().len(),fields);
                if name=="telemetry" {
                    assert_eq!(u64::try_from(&field("stream_id")?)?,u64::MAX);
                    assert_eq!(u64::try_from(&field("sample_seq")?)?,row as u64);
                    assert_eq!(i64::try_from(&field("event_ns")?)?,[i64::MIN,-10,0,10,i64::MAX][row]);
                    assert_eq!(f64::try_from(&field("reading")?)?.to_bits(),[-0.0,12.5,-1.75,0.0,1.0_f64][row].to_bits());
                } else {
                    assert_eq!(u64::try_from(&field("entity")?)?,[0,42,1<<63,u64::MAX][row]);
                    for p in 0..16 {
                        assert_eq!(i64::try_from(&field(&format!("p_{p:08x}"))?)?,row as i64*17-p);
                    }
                }
            }
            println!("official vortex=0.69.0 {name} {len} rows {fields} columns {} typed values exact",len*fields);
        }
        Ok(())
    })
}
