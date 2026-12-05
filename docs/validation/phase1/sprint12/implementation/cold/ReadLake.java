import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.*;
import org.apache.hadoop.conf.Configuration;
import org.apache.iceberg.*;
import org.apache.iceberg.data.IcebergGenerics;
import org.apache.iceberg.data.Record;
import org.apache.iceberg.hadoop.HadoopFileIO;
import org.apache.iceberg.io.InputFile;
import org.apache.iceberg.puffin.Puffin;
import org.apache.iceberg.variants.Variant;
import org.apache.iceberg.variants.VariantMetadata;
import org.apache.iceberg.variants.VariantValue;
import org.apache.iceberg.shaded.org.apache.parquet.hadoop.ParquetReader;
import org.apache.iceberg.shaded.org.apache.parquet.hadoop.example.GroupReadSupport;
import org.apache.iceberg.shaded.org.apache.parquet.example.data.Group;
import org.apache.iceberg.shaded.org.apache.parquet.hadoop.ParquetFileReader;
import org.apache.iceberg.shaded.org.apache.parquet.hadoop.util.HadoopInputFile;

/** Independent optimizer, snapshot planning, schema resolution, lineage and Variant decoding. */
public class ReadLake {
    static void require(boolean ok, String message) { if (!ok) throw new AssertionError(message); }
    static class ReaderIO extends HadoopFileIO {
        boolean denyPuffin;
        ReaderIO() { super(new Configuration()); }
        void check(String path){if(denyPuffin && path.endsWith(".puffin"))throw new AssertionError("optional stats were required");}
        @Override public InputFile newInputFile(String path){check(path);return super.newInputFile(path);}
        @Override public InputFile newInputFile(String path,long length){check(path);return super.newInputFile(path,length);}
    }
    static long fixed(Object data) {
        byte[] b = data instanceof byte[] a ? a : bytes((ByteBuffer)data);
        require(b.length==4 || b.length==8,"wrong identifier length");
        long n=0;for(byte x:b)n=(n<<8)|(x&255);
        return n;
    }
    static byte[] bytes(ByteBuffer buf){var b=buf.duplicate();var out=new byte[b.remaining()];b.get(out);return out;}
    static String rowKey(long s,long p,long start,Object end){return (s&0xffffffffffL)+"/"+p+"/"+start+"/"+end;}
    static Set<String> oracle(int table,int generation){
        var expected=new TreeSet<String>();
        if(table==0){expected.add(rowKey(1,0,0,generation==1?null:5));if(generation==2)expected.add(rowKey(1,0,8,null));if(generation>1)expected.add(rowKey(2,0,0,null));}
        else if(table==1){expected.add(rowKey(1,7,0,generation==1?null:5));if(generation==2)expected.add(rowKey(1,7,8,null));if(generation>1)expected.add(rowKey(2,3,0,null));}
        else {for(int pred:new int[]{5,8}){expected.add(rowKey(1,pred,0,generation==1?null:5));if(generation==2)expected.add(rowKey(1,pred,8,null));}}
        return expected;
    }
    // File-level reader bypasses Iceberg table planning; it sees the Parquet
    // physical schema, actual definition levels and Variant metadata/value buffers.
    static int physical(Path file,String field,Set<String> expected,int tableIndex)throws Exception{
        var path=new org.apache.hadoop.fs.Path(file.toUri());
        var conf=new Configuration();
        try(var footer=ParquetFileReader.open(HadoopInputFile.fromPath(path,conf))){
            var col=footer.getFileMetaData().getSchema().getType(field);
            require(col.getLogicalTypeAnnotation().toString().toUpperCase(Locale.ROOT).contains("VARIANT"),"file lacks VARIANT");
            require(col.getId()!=null && col.getId().intValue()==5,"incorrect Variant field ID");
            for(var child:col.asGroupType().getFields())require(child.getId()==null,"Variant child has Iceberg ID");
        }
        var rows=new TreeSet<String>();
        try(var reader=ParquetReader.builder(new GroupReadSupport(),path).withConf(conf).build()){
            Group row;while((row=reader.read())!=null){
                var group=row.getGroup(field,0);
                var m=VariantMetadata.from(group.getBinary("metadata",0).toByteBuffer().order(java.nio.ByteOrder.LITTLE_ENDIAN));
                var v=VariantValue.from(m,group.getBinary("value",0).toByteBuffer().order(java.nio.ByteOrder.LITTLE_ENDIAN));
                var s=fixed(row.getBinary(tableIndex==0?"entity_id":"s",0).getBytes());
                var pred=tableIndex==0?0:fixed(row.getBinary("p",0).getBytes());
                if(tableIndex==0)require(v.asObject().numFields()==0,"unexpected overflow");
                else if(pred==3)require(v.asPrimitive().get().toString().equals("lake"),"wrong UTF-8");
                else require((fixed(v.asPrimitive().get())&0xffffffffffL)==8,"wrong target");
                Long end=row.getFieldRepetitionCount("valid_end")==0?null:row.getLong("valid_end",0);
                require(rows.add(rowKey(s,pred,row.getLong("valid_start",0),end)),"duplicate physical row");
            }
        }
        require(rows.equals(expected),"file-level rows differ "+rows+" vs "+expected);
        return rows.size();
    }

    /** Compile the frozen UNION ALL view grammar and execute its scans on native Iceberg tables. */
    static int aligned(Path base, int generation) throws Exception {
        String sql = Files.readString(base.resolve("aligned.sql"));
        var grammar = java.util.regex.Pattern.compile("SELECT \\* FROM facts_stated FOR VERSION AS OF ([0-9]+)\\s+UNION ALL\\s+SELECT \\* FROM facts_inferred FOR VERSION AS OF ([0-9]+)\\s*");
        var m = grammar.matcher(sql);
        require(m.matches(), "unsupported or unbound aligned view");
        var expected = new TreeSet<String>();
        var actual = new TreeSet<String>();
        var names = List.of("objects_shredded","facts_stated","facts_inferred");
        var binding = org.apache.iceberg.util.JsonUtil.parse(
            Files.readString(base.resolve("alignment.json")), node -> node);
        require(binding.get("tables").size()==3, "incomplete table directory");
        for (int tableIndex=0;tableIndex<3;tableIndex++) {
            String name=names.get(tableIndex);
            var entry=binding.get("tables").get(tableIndex);
            require(entry.get("name").asText().equals(name), "wrong binding order");
            String metadata=entry.get("metadata-uri").asText();
            require(Path.of(URI.create(metadata)).toRealPath().equals(
                base.resolve(name+"/metadata/v"+generation+".metadata.json").toRealPath()), "metadata outside view");
            try(var io=new ReaderIO()){
                var ops=new StaticTableOperations(metadata,io);
                var table=new BaseTable(ops,name);
                long id=entry.get("snapshot-id").asLong();
                require(table.currentSnapshot().snapshotId()==id &&
                    ops.current().uuid().equals(entry.get("table-uuid").asText()), "wrong snapshot or UUID");
                if(tableIndex==0)continue;
                require(Long.parseLong(m.group(tableIndex))==id, "SQL snapshot mismatch");
                for(String key:oracle(tableIndex,generation))expected.add(name+"/"+key);
                try(var reader=IcebergGenerics.read(table).useSnapshot(id).build()){
                    for(var row:reader){
                        String value=rowKey(fixed(row.getField("s")),fixed(row.getField("p")),
                            (long)row.getField("valid_start"),row.getField("valid_end"));
                        require(actual.add(name+"/"+value),"duplicate union row");
                    }
                }
            }
        }
        require(expected.equals(actual), "aligned closure differs from truth");
        return actual.size();
    }
    static void writerControl() throws Exception {
        try(var catalog=new org.apache.iceberg.inmemory.InMemoryCatalog()){
            catalog.initialize("control",Map.of("warehouse","memory:/positive"));
            var ns=org.apache.iceberg.catalog.Namespace.of("public");
            catalog.createNamespace(ns);
            var schema=new Schema(org.apache.iceberg.types.Types.NestedField.required(
                1,"payload",org.apache.iceberg.types.Types.VariantType.get()));
            var table=catalog.buildTable(org.apache.iceberg.catalog.TableIdentifier.of(ns,"positive"),schema)
                .withProperty("format-version","3").withProperty("write.parquet.compression-codec","uncompressed").create();
            Set<Long> expected=new TreeSet<>();
            for(long n:new long[]{-42,17}){
                long count=expected.size();
                var row=org.apache.iceberg.data.GenericRecord.create(schema);
                row.setField("payload",Variant.of(org.apache.iceberg.variants.Variants.emptyMetadata(),
                    org.apache.iceberg.variants.Variants.of(n)));
                var file=table.io().newOutputFile(table.location()+"/data/"+count+".parquet");
                var writer=org.apache.iceberg.parquet.Parquet.writeData(file).forTable(table)
                    .createWriterFunc(org.apache.iceberg.data.parquet.GenericParquetWriter::create)
                    .<Record>build();
                try(writer){writer.write(row);}
                table.newAppend().appendFile(writer.toDataFile()).commit();
                long snap=table.currentSnapshot().snapshotId();
                expected.add(n);
                Set<Long> values=new TreeSet<>(),lineage=new TreeSet<>();
                try(var rows=IcebergGenerics.read(table).useSnapshot(snap)
                        .project(MetadataColumns.schemaWithRowLineage(table.schema())).build()){
                    for(var result:rows){
                        values.add((Long)((Variant)result.getField("payload")).value().asPrimitive().get());
                        lineage.add((Long)result.getField("_row_id"));
                    }
                }
                var expectedIds=count==0?Set.of(0L):Set.of(0L,1L);
                require(values.equals(expected)&&lineage.equals(expectedIds),"official writer control");
            }
        }
        System.out.println("official_iceberg_writer_v3_control_snapshots=2 signed_variant_rows_read=3 differences=0");
    }
    public static void main(String[] args)throws Exception{
        require(IcebergBuild.version().equals("1.12.0"),"unexpected Iceberg runtime "+IcebergBuild.version());
        writerControl();
        if (args.length==1 && args[0].equals("--control"))return;
        Path base=Path.of(args[0]);String[] names={"objects_shredded","facts_stated","facts_inferred"};
        int scans=0,total=0,filesRead=0,proofs=0,puffin=0,physicalRows=0;
        for(int tableIndex=0;tableIndex<names.length;tableIndex++){
            var dir=base.resolve(names[tableIndex]);try(var io=new ReaderIO()){
                var ops=new StaticTableOperations(dir.resolve("metadata/v3.metadata.json").toUri().toString(),io);
                var table=new BaseTable(ops,names[tableIndex]);var meta=ops.current();
                require(meta.formatVersion()==3 && meta.snapshots().size()==3 && table.statisticsFiles().size()==3,"history missing");
                long next=0;
                for(int j=0;j<3;j++){
                    var snapshot=meta.snapshots().get(j);var expected=oracle(tableIndex,j+1);
                    var id=snapshot.snapshotId();long first=next;next+=expected.size();
                    require(snapshot.sequenceNumber()==j+1 && snapshot.firstRowId()==first,"row lineage root");
                    physicalRows+=physical(dir.resolve("data/"+id+".parquet"),tableIndex==0?"_variant_overflow":"object",expected,tableIndex);
                    var stats=table.statisticsFiles().stream().filter(s->s.snapshotId()==id).findFirst().orElseThrow();
                    io.denyPuffin=false;
                    try(var side=Puffin.read(io.newInputFile(stats.path())).withFileSize(stats.fileSizeInBytes()).withFooterSize(stats.fileFooterSizeInBytes()).build()){
                        var blobs=side.fileMetadata().blobs(); require(!blobs.isEmpty(),"no Bloom entries");puffin+=blobs.size();
                    }
                    for(boolean blocked:new boolean[]{false,true}){
                        io.denyPuffin=blocked;
                        try(var files=table.newScan().useSnapshot(id).planFiles()){
                            int n=0;for(var f:files){var p=Path.of(URI.create(f.file().location()));require(p.getFileName().toString().equals(id+".parquet"),"unregistered data file");n++;}
                            require(n==1,"snapshot must select one complete projection");filesRead+=n;
                        }
                        var observed=new TreeSet<String>();var ids=new TreeSet<Long>();
                        try(var rs=IcebergGenerics.read(table).useSnapshot(id).project(MetadataColumns.schemaWithRowLineage(table.schema())).build()){
                            for(Record r:rs){
                                long s=fixed(r.getField(tableIndex==0?"entity_id":"s"));
                                long p=tableIndex==0?0:fixed(r.getField("p"));
                                long start=(long)r.getField("valid_start");Object end=r.getField("valid_end");
                                require(observed.add(rowKey(s,p,start,end)),"duplicate row");
                                long rowId=(long)r.getField("_row_id");require(ids.add(rowId)&&rowId>=first&&rowId<next,"row-id range");
                                require(((Long)r.getField("_last_updated_sequence_number"))==j+1L,"sequence inheritance");
                                if(tableIndex==0){
                                    var tail=((Variant)r.getField("_variant_overflow")).value().asObject();
                                    require(tail.numFields()==0,"unexpected secret or duplicated field");
                                    String col=(s&0xffffffffffL)==1?"p_00000007":"p_00000003";
                                    var values=(List<?>)r.getField(col);require(values.size()==1,"lost strong value");
                                    if(col.endsWith("03"))require(values.getFirst().toString().equals("lake"),"UTF-8 object value");
                                    else require((fixed(values.getFirst())&0xffffffffffL)==8,"fixed node target");
                                }else{
                                    var v=((Variant)r.getField("object")).value().asPrimitive().get();
                                    if(p==3){require(v.toString().equals("lake"),"Variant UTF-8");require(r.getField("trust").toString().equals("ExternalUntrusted"),"taint loss");}
                                    else require((fixed(v)&0xffffffffffL)==8,"Variant node");
                                    if(tableIndex==2){var pr=((Variant)r.getField("proofs")).value().asArray();require(pr.numElements()==1,"hidden or missing proof");
                                        var proof=pr.get(0).asObject();
                                        var leaves=proof.get("leaves").asArray();
                                        require(leaves.numElements()==1 && (fixed(leaves.get(0).asPrimitive().get())&0xffffffffffL)==(start==8?11:10),"wrong authorized proof root");
                                        proofs+=pr.numElements();}
                                }
                            }
                        }
                        require(observed.equals(expected),"table="+names[tableIndex]+" epoch="+j+" observed="+observed+" expected="+expected);
                        total+=observed.size();scans++;
                        System.out.printf("table=%s snapshot=%d deny_puffin=%s rows=%d first_row_id=%d differences=0%n",names[tableIndex],id,blocked,ids.size(),first);
                    }
                }
                require(meta.nextRowId()==next,"wrong next-row-id");
            }
        }
        require(scans==18 && filesRead==18 && proofs>0 && physicalRows==20,"incomplete panel");
        require(args.length==4, "expected E1, E2 and E3 source-scoped directories");
        int alignedRows=0;
        for(int i=1;i<=3;i++)alignedRows+=aligned(Path.of(args[i]),i);
        require(alignedRows==14,"incomplete aligned results");
        System.out.printf("aligned_snapshots=3 aligned_rows=%d differences=0%n",alignedRows);
        System.out.printf("parquet_files=9 physical_rows=%d variant_id_and_children_differences=0%n",physicalRows);
        System.out.printf("iceberg=1.12.0 tables=3 generations=3 scans=%d rows=%d plans=%d proofs=%d bloom_descriptors=%d decoys_seen=0 differences=0%n",scans,total,filesRead,proofs,puffin);
    }
}
