import java.net.URI;
import java.nio.file.Path;
import java.util.TreeSet;
import org.apache.iceberg.BaseTable;
import org.apache.iceberg.MetadataColumns;
import org.apache.iceberg.StaticTableOperations;
import org.apache.iceberg.data.IcebergGenerics;
import org.apache.iceberg.variants.Variant;

/** Open the directory delivered solely under the row-scoped lake grant, after its source was removed. */
class ReadDelivery {
    public static void main(String[] args) throws Exception{
        Path root=Path.of(args[0]).toRealPath();
        int scans=0,rows=0;
        for(String name:new String[]{"objects_shredded","facts_stated","facts_inferred"}){
            Path dir=root.resolve(name);
            try(var io=new ReadLake.ReaderIO()){
                io.denyPuffin=true;var ops=new StaticTableOperations(dir.resolve("metadata/v3.metadata.json").toUri().toString(),io);
                var meta=ops.current();var table=new BaseTable(ops,name);
                ReadLake.require(meta.formatVersion()==3&&meta.snapshots().size()==3,"incomplete file delivery");
                for(int i=0;i<3;i++){
                    long snap=meta.snapshots().get(i).snapshotId();var observed=new TreeSet<Long>();
                    try(var tasks=table.newScan().useSnapshot(snap).planFiles()){
                        for(var task:tasks)ReadLake.require(Path.of(URI.create(task.file().location())).toRealPath().startsWith(dir),"refers to an external file");
                    }
                    try(var stream=IcebergGenerics.read(table).useSnapshot(snap).project(MetadataColumns.schemaWithRowLineage(table.schema())).build()){
                        for(var row:stream){
                            boolean obj=name.equals("objects_shredded");long id=ReadLake.fixed(row.getField(obj?"entity_id":"s"))&0xffffffffffL;
                            ReadLake.require(observed.add(id),"duplicate entity");
                            if(!obj){var v=(Variant)row.getField("object");ReadLake.require((ReadLake.fixed(v.value().asPrimitive().get())&0xffffffffffL)==10,"wrong object");}
                            ReadLake.require(row.getField("_row_id")!=null,"missing lineage");rows++;
                        }
                    }
                    var expected=new TreeSet<Long>();if(!name.equals("facts_inferred"))for(long j=1;j<=i+1;j++)expected.add(j);
                    ReadLake.require(expected.equals(observed),"scope or history mismatch "+observed);
                    scans++;System.out.printf("delivered table=%s snapshot=%d rows=%s%n",name,snap,observed);
                }
            }
        }
        ReadLake.require(rows==12&&scans==9,"incomplete delivery verification");
        System.out.printf("iceberg=1.12.0 delivered_scans=%d rows=%d secret_entities=0 source_file_reads=0 differences=0%n",scans,rows);
    }
}
