//! Standalone experiment host, Rust 1.90 release. Original D2 requests.
#![forbid(unsafe_code)]
include!(env!("D2_READ"));
use std::time::Instant;
use std::hint::black_box;
#[cfg(sprint16)]
use ontobase_query::CacheMode;

fn anchor(path:&Path)->(NodeId,String){
    let h=std::fs::read_to_string(path.with_extension("anchor")).unwrap();
    (NodeId::from_be_bytes(u64::from_str_radix(&h,16).unwrap().to_be_bytes()).unwrap(),h)
}
fn request<'a>(db:&'a Embedded,path:&Path,mode:&'a str,op:&'a str)->Request<'a>{
    let (a,h)=anchor(path);
    Request{db,mode,op,a,text:query_text(op),params:BTreeMap::from([("anchor".to_owned(),json!(h))])}
}
async fn setup_cache(_db:&Embedded,_scheme:&str,_mode:&str){
    #[cfg(sprint16)]
    if _scheme!="off" {
        let mut ctx=_db.context("reader","public",None,None).await.unwrap();
        if _mode=="privileged_global" {ctx.policy_tags.insert("private".into());}
        _db.enable_view_cache(0,&ctx,if _scheme=="closure"{CacheMode::Closure}else{CacheMode::Projection}).unwrap();
    }
}
fn stats(_db:&Embedded)->Value{
    #[cfg(sprint16)]
    return json!(_db.host().view_cache_stats(0));
    #[cfg(not(sprint16))]
    Value::Null
}
async fn experiment(args:&[String])->Value{
    let path=Path::new(&args[2]);
    let mode=&args[3];
    let scheme=&args[4];
    let db=Embedded::open(path,T,"main").await.unwrap();
    setup_cache(&db,scheme,mode).await;
    let ops=["native_point","native_two","pgq_point","pgq_two","gql_point","gql_two","sparql_point","sparql_two","sparql_construct"];
    let mut rows=vec![];
    if args[1]=="pairs"{
        let other=Path::new(&args[5]);
        let b=Embedded::open(other,T,"main").await.unwrap();
        setup_cache(&b,scheme,mode).await;
        for op in ops {
            let a=request(&db,path,mode,op);
            let b=request(&b,other,mode,op);
            let mut times=vec![];
            for i in 0..120 {
                let mut v=[0u64;2];
                for j in [i%2,1-i%2]{
                    let now=Instant::now();
                    assert_eq!(black_box([&a,&b][j].run().await).unwrap(),1);
                    v[j]=now.elapsed().as_nanos() as u64;
                }
                times.push(v);
            }
            rows.push(json!({"op":op,"warm":&times[..20],"ns":&times[20..]}));
        }
    } else {
        for op in ops {
            let r=request(&db,path,mode,op);
            let mut times=vec![];
            for _ in 0..120{
                let now=Instant::now();
                assert_eq!(black_box(r.run().await).unwrap(),1);
                times.push(now.elapsed().as_nanos() as u64);
            }
            rows.push(json!({"op":op,"warm":&times[..20],"ns":&times[20..]}));
        }
    }
    json!({"arm":scheme,"mode":mode,"cells":rows,"hits_fills":stats(&db)})
}
fn main(){
    let args=std::env::args().collect::<Vec<_>>();
    if args[1]=="seed"{
        println!("{}",run(&args));
    }else{
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        println!("{}",rt.block_on(experiment(&args)));
    }
}