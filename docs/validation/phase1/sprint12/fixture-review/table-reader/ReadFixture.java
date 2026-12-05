import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import org.apache.hadoop.conf.Configuration;
import org.apache.iceberg.BaseTable;
import org.apache.iceberg.FileScanTask;
import org.apache.iceberg.IcebergBuild;
import org.apache.iceberg.MetadataColumns;
import org.apache.iceberg.StaticTableOperations;
import org.apache.iceberg.StatisticsFile;
import org.apache.iceberg.Table;
import org.apache.iceberg.data.IcebergGenerics;
import org.apache.iceberg.data.Record;
import org.apache.iceberg.hadoop.HadoopFileIO;
import org.apache.iceberg.io.CloseableIterable;
import org.apache.iceberg.io.InputFile;
import org.apache.iceberg.puffin.Puffin;
import org.apache.iceberg.types.Type;
import org.apache.iceberg.variants.Variant;

/** Only Apache Iceberg performs table planning, row-lineage inheritance and data decoding. */
public class ReadFixture {
    record Row(long entity, String type, Object value, long rowId, long lastUpdated) {}

    static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    // Keep the original table metadata. Fail the scan if an optional sidecar is opened.
    static final class ObservedIO extends HadoopFileIO {
        final boolean blockSidecars;
        int sidecars;
        ObservedIO(boolean blockSidecars) {
            super(new Configuration());
            this.blockSidecars = blockSidecars;
        }
        void observe(String path) {
            if (path.endsWith(".puffin")) {
                sidecars++;
                check(!blockSidecars, "scan requires an optional sidecar " + path);
            }
        }
        @Override public InputFile newInputFile(String path) {
            observe(path);
            return super.newInputFile(path);
        }
        @Override public InputFile newInputFile(String path, long length) {
            observe(path);
            return super.newInputFile(path, length);
        }
    }

    static Table open(Path tableDir, ObservedIO io, int generation) {
        var location = tableDir.resolve("metadata/v" + generation + ".metadata.json").toUri().toString();
        var ops = new StaticTableOperations(location, io);
        var meta = ops.current();
        check(meta.formatVersion() == 3 && meta.nextRowId() == 2L * generation, "bad v3 row lineage root");
        var table = new BaseTable(ops, "demo.objects");
        check(table.schema().findType("_variant_overflow").typeId() == Type.TypeID.VARIANT,
              "overflow must be Iceberg logical type variant");
        check(table.snapshot(101).parentId() == null, "unexpected root snapshot parent");
        if (generation == 1) {
            check(table.currentSnapshot().snapshotId() == 101L && table.snapshot(202) == null,
                  "generation one contains future data");
        } else {
            check(table.snapshot(202).parentId().equals(101L), "expected history 101 -> 202");
            check(table.currentSnapshot().snapshotId() == 202L, "expected latest 202");
            check(table.statisticsFiles().size() == 1, "expected registered statistics");
        }
        return table;
    }

    static void validateSidecar(Table table) throws Exception {
        StatisticsFile stats = table.statisticsFiles().getFirst();
        check(stats.snapshotId() == 202L, "statistics scope");
        try (var reader = Puffin.read(table.io().newInputFile(stats.path())).build()) {
            var blobs = reader.fileMetadata().blobs();
            check(blobs.size() == 1, "blob count");
            var b = blobs.getFirst();
            check(b.type().equals("org.ontobase.fixture.marker.v1")
                    && b.inputFields().equals(List.of(10))
                    && b.snapshotId() == 202L && b.sequenceNumber() == 2L, "blob identity");
            var stored = reader.readAll(blobs).iterator().next().second();
            var contents = StandardCharsets.UTF_8.decode(stored.duplicate()).toString();
            check(contents.equals("ontobase-variant-202"), "unexpected Puffin payload");
            System.out.printf("registered-puffin type=%s snapshot=%d sequence=%d fields=%s payload=%s%n",
                b.type(), b.snapshotId(), b.sequenceNumber(), b.inputFields(), contents);
        }
    }

    static List<Row> read(Table table, long snapshot, boolean blocked) throws Exception {
        Set<String> files = new HashSet<>();
        try (CloseableIterable<FileScanTask> tasks = table.newScan().useSnapshot(snapshot).planFiles()) {
            for (var task : tasks) {
                String leaf = Path.of(URI.create(task.file().location())).getFileName().toString();
                check(!leaf.equals("unlisted.parquet"), "unpublished data file entered the plan");
                check(files.add(leaf), "duplicate data file " + leaf);
            }
        }
        check(files.size() == (snapshot == 101 ? 1 : 2), "planned file count " + files);

        List<Row> result = new ArrayList<>();
        try (CloseableIterable<Record> records = IcebergGenerics.read(table)
                 .useSnapshot(snapshot).project(MetadataColumns.schemaWithRowLineage(table.schema())).build()) {
            for (Record record : records) {
                Variant v = (Variant) record.getField("_variant_overflow");
                check(v != null, "a Variant null must not become an SQL null");
                var value = v.value().asPrimitive();
                result.add(new Row((Long) record.getField("entity_id"), value.type().name(), value.get(),
                    (Long) record.getField("_row_id"), (Long) record.getField("_last_updated_sequence_number")));
            }
        }
        result.sort(Comparator.comparingLong(Row::entity));
        var oracle = List.of(new Row(11,"STRING","lake",0,1), new Row(12,"INT64",-42L,1,1),
                             new Row(21,"NULL",null,2,2), new Row(22,"BOOLEAN_TRUE",true,3,2));
        check(result.equals(snapshot == 101 ? oracle.subList(0, 2) : oracle), "unexpected rows " + result);
        System.out.printf("snapshot=%d block-puffin=%s planned=%s rows=%s%n",
            snapshot, blocked, files.stream().sorted().toList(), result);
        return result;
    }

    public static void main(String[] args) throws Exception {
        Path tableDir = Path.of(args[0]).toAbsolutePath();
        check(Files.size(tableDir.resolve("data/unlisted.parquet")) > 0, "missing decoy");
        System.out.println("runtime=" + Runtime.version() + " reader=" + IcebergBuild.fullVersion());
        List<List<Row>> control = new ArrayList<>();
        for (boolean blocked : List.of(false, true)) {
            try (ObservedIO io = new ObservedIO(blocked)) {
                Table table = open(tableDir, io, 2);
                if (!blocked) validateSidecar(table);
                int before = io.sidecars;
                List<List<Row>> panel = List.of(read(table, 101, blocked), read(table, 202, blocked));
                check(io.sidecars == before, "unexpected Puffin access while scanning data");
                if (!blocked) control.addAll(panel);
                else check(panel.equals(control), "Puffin changed the data or row lineage");
            }
        }
        try (ObservedIO io = new ObservedIO(true)) {
            var old = open(tableDir, io, 1);
            check(read(old, 101, true).equals(control.getFirst()), "frozen generation changed");
            check(io.sidecars == 0, "frozen generation unexpectedly accessed statistics");
        }
        System.out.println("metadata-generations=2 snapshots=2 scans=5 decoy-rows=0 "
                + "sidecar-opens-during-scans=0 oracle-differences=0");
    }
}
