import java.nio.file.Path;
import java.util.HashSet;
import java.util.List;
import org.apache.iceberg.BaseTable;
import org.apache.iceberg.StaticTableOperations;
import org.apache.iceberg.data.IcebergGenerics;
import org.apache.iceberg.variants.Variant;

/** Check the production-file strong-column threshold using only Apache Iceberg. */
class ReadPromotion {
    private static String col(int id) { return String.format("p_%08x",id); }
    private static boolean target(Object value) { return (ReadLake.fixed(value)&0xffffffffffL)==10; }
    public static void main(String[] args) throws Exception {
        int factCount=0, objectCount=0;
        for (boolean schema:new boolean[]{false,true}) {
            Path base=Path.of(args[0],schema?"schema":"reader");
            for (String name:List.of("objects_shredded","facts_stated","facts_inferred")) {
                var seen=new HashSet<Long>();
                try(var io=new ReadLake.ReaderIO()){
                    var ops=new StaticTableOperations(base.resolve(name+"/metadata/v1.metadata.json").toUri().toString(),io);
                    var table=new BaseTable(ops,name);
                    var binding=org.apache.iceberg.util.JsonUtil.parse(
                        java.nio.file.Files.readString(base.resolve("alignment.json")),node->node);
                    long id=0;
                    for (var item:binding.get("tables"))
                        if (name.equals(item.get("name").asText())) id=item.get("snapshot-id").asLong();
                    ReadLake.require(id>0 && table.currentSnapshot().snapshotId()==id,"wrong scope or snapshot");
                    boolean objects=name.equals("objects_shredded");
                    if(objects) for(int p=2;p<=7;p++)
                        ReadLake.require((table.schema().findField(col(p))!=null)==(p==2||p==4||p==5||(schema&&p>=6)),"schema promotion "+p);
                    try(var rows=IcebergGenerics.read(table).useSnapshot(id).build()){
                        for(var row:rows){
                            if(objects){
                                long entity=ReadLake.fixed(row.getField("entity_id"))&0xffffffffffL;
                                ReadLake.require(entity>=1&&entity<=100&&seen.add(entity),"incorrect object row");
                                for (int p:new int[]{2,4,5,6,7}) {
                                    if(p>=6&&!schema)continue;
                                    Object field=row.getField(col(p));
                                    boolean exists=entity<=switch(p){case 2->100;case 4->5;case 5->1;default->0;};
                                    ReadLake.require((field!=null)==exists,"incorrect strong column validity");
                                    if(exists){var list=(List<?>)field;ReadLake.require(list.size()==1&&target(list.getFirst()),"wrong promoted value");}
                                }
                                var tail=((Variant)row.getField("_variant_overflow")).value().asObject();
                                ReadLake.require(tail.numFields()==(entity<=4?1:0),"wrong overflow arity");
                                if(entity<=4){
                                    var values=tail.get(col(3)).asArray();
                                    ReadLake.require(values.numElements()==1&&target(values.get(0).asPrimitive().get()),"wrong 4% tail value");
                                }
                                objectCount++;
                            }else{
                                long entity=ReadLake.fixed(row.getField("s"))&0xffffffffffL;
                                long pred=ReadLake.fixed(row.getField("p"));
                                long max=switch((int)pred){case 2->100;case 3->4;case 4->5;case 5->1;default->0;};
                                ReadLake.require(entity>=1&&entity<=max&&seen.add(pred*1000+entity),"hidden, duplicate or extra fact");
                                ReadLake.require(target(((Variant)row.getField("object")).value().asPrimitive().get()),"wrong fact value");
                                factCount++;
                            }
                        }
                    }
                    ReadLake.require(seen.size()==(objects?100:name.equals("facts_stated")?110:0),"wrong row count");
                }
            }
        }
        ReadLake.require(objectCount==200&&factCount==220,"incomplete domain panel");
        System.out.printf("iceberg=1.12.0 scoped_schemas=2 explicit_snapshot_scans=6 object_rows=%d fact_rows=%d coverage_4pct_overflow=8 coverage_5pct_strong=10 sparse_core_cells=2 all_null_disclosed_cells=200 hidden_values=0 differences=0%n",objectCount,factCount);
    }
}
