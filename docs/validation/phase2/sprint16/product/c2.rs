//! Standalone cold/keyed deadline probe using the archived D2 and C2 inputs.
#![forbid(unsafe_code)]
include!(env!("D2_READ"));
use std::time::Instant;
#[cfg(sprint16)]
use ontobase_cli_sdk::interop::{SparqlExecutionOptions,sparql_with_options};
type Test<T> = std::result::Result<T,Box<dyn std::error::Error>>;
fn main()->Test<()> {
    let args=std::env::args().collect::<Vec<_>>();
    if args[1]=="seed"{println!("{}",run(&args));return Ok(())}
    let path=Path::new(&args[2]);let stress=matches!(args[1].as_str(),"global"|"stress");
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        if !stress && !path.exists(){
            let db=Embedded::open(path,T,"main").await?;
            db.define_schema(&serde_json::from_slice::<OntologyDefinition>(&std::fs::read("schema.json")?)?,SchemaEpoch(0)).await?;
            for ns in ["default","private"]{
                let ctx=db.context("operator",ns,None,None).await?;
                let r=import_rdf(&db,&ctx,Format::Turtle,&std::fs::read(format!("{ns}.ttl"))?,None,&format!("expc-42-{ns}"),&CallCancel::default()).await?;
                db.wait(r.commit,Duration::from_secs(120)).await?;
            }
        }
        let db=Embedded::open(path,T,"main").await?;
        let bank:Vec<String>=if stress{vec![]}else{serde_json::from_slice(&std::fs::read("points.json")?)?};
        for &(at,secs) in if stress { &[(42,10u64),(42,60)][..] } else { &[(6,10),(10,10)][..] }{
            let view=if at==10 || args[1]=="stress" {GovernanceView::AuthorizedDomain}else{GovernanceView::Global};
            let mut ctx=db.context("reader",if stress{"public"}else{"default"},None,Some(TimestampNs(at))).await?;
            if stress {ctx.policy_tags.insert("private".into());}
            let b=if stress{ReasoningBudget{max_bytes:1024<<20,..Default::default()}}else{Default::default()};
            #[cfg(sprint16)]
            if stress||args[1]=="projection"{
                db.enable_view_cache(0,&ctx,ontobase_query::CacheMode::Projection)?;
            }
            for &op in if args[1]=="global" {&["mixed"][..]}else if stress { &["sparql_point","sparql_two","sparql_construct"][..] }else{ &["static_or_temporal"][..] }{
                let mut times=vec![];
                let mut expected=BTreeMap::new();
                for i in 0..120 {
                    let operation=if op=="mixed" {["sparql_point","sparql_two","sparql_construct"][i%3]}else{op};
                    let q=if stress {query_text(operation)}else{bank[i].clone()};
                    let start=Instant::now();
                    let v=if secs==10{sparql_bounded_with_view(&db,ctx.clone(),&q,b,view).await?}else{
                        #[cfg(sprint16)] {sparql_with_options(&db,ctx.clone(),&q,b,view,SparqlExecutionOptions{timeout:Duration::from_secs(secs)}).await?}
                        #[cfg(not(sprint16))] {unreachable!()}
                    };
                    times.push(start.elapsed().as_nanos() as u64);if op=="mixed"&&i%10==0{eprintln!("mixed t={secs} q={i} ns={}",times[i]);}
                    assert_eq!(v["rows"].as_array().unwrap().len(),1);
                    if stress {assert_eq!(&v,expected.entry(operation).or_insert_with(||v.clone()));}
                    #[cfg(sprint16)]
                    if i==0 && stress {
                        eprintln!("first {op} {:?} ns={}",db.host().view_cache_stats(0),times[0]);
                        if op=="mixed"{assert_eq!(db.host().view_cache_stats(0),(0,0));}else{assert!(db.host().view_cache_stats(0).1>=1);}
                    }
                }
                #[cfg(sprint16)] let hits=json!(db.host().view_cache_stats(0));
                #[cfg(not(sprint16))] let hits=Value::Null;
                #[cfg(sprint16)]
                if stress{
                    let e=sparql_with_options(&db,ctx.clone(),&query_text("sparql_point"),b,view,SparqlExecutionOptions{timeout:Duration::from_nanos(1)}).await.unwrap_err();
                    assert!(format!("{e:?}").contains("Timeout"),"{e:?}");
                }
                println!("{}",json!({"at":at,"op":op,"requested_seconds":secs,"cold_ns":times[0],"warm":&times[..20],"ns":&times[20..],"hits_fills":hits,"rows_per_query":1,"tiny_timeout_checked":stress}));
            }
        }
        Ok(())
    })
}
