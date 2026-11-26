use super::*;

const SITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nlog/site");

fn fixture() -> String {
    std::fs::read_to_string(std::path::Path::new(SITE).join("config/NLog.config")).unwrap()
}

fn target(src: &str, label: &str) -> Editable {
    editable(src)
        .into_iter()
        .find(|e| e.label.contains(label))
        .unwrap_or_else(|| panic!("no target {label}"))
}

#[test]
fn lists_targets_with_their_shape_and_what_they_write() {
    let src = fixture();
    let all = editable(&src);
    let labels: Vec<&str> = all.iter().map(|e| e.label.as_str()).collect();
    // Wrappers are not listed; an unnamed inner target takes the wrapper's name.
    assert_eq!(
        labels,
        [
            "\u{201c}file\u{201d} (File)",
            "\u{201c}database\u{201d} (Database)",
            "\u{201c}audit\u{201d} (Database)",
            "\u{201c}legacy\u{201d} (Database)",
            "\u{201c}reports\u{201d} (Database)",
            "\u{201c}ops\u{201d} (File)",
        ]
    );
    let db = target(&src, "database");
    assert_eq!(
        db.shape,
        Shape::Database {
            table: Some("dbo.Logs".into()),
            columns: vec!["Logged".into(), "Level".into(), "Message".into()]
        }
    );
    assert_eq!(db.present, ["time", "level", "message"]);
    let file = target(&src, "file");
    assert!(file.present.contains(&"exception"));
    assert_eq!(
        file.columns.first().map(|c| c.1.as_str()),
        Some("${longdate}")
    );
    // No layout: NLog's default, which includes the exception.
    let ops = target(&src, "ops");
    assert_eq!(ops.shape, Shape::Plain { layout: None });
    assert!(ops.present.contains(&"exception"));
}

#[test]
fn database_field_adds_parameter_and_insert_column() {
    let src = fixture();
    let db = target(&src, "database");
    let plan = add_fields(&src, db.target, &["exception", "url", "level"]).unwrap();
    // `level` is already there: skipped.
    assert_eq!(
        plan.changes,
        [
            "Added parameter @Exception",
            "Added parameter @RequestUrl",
            "Added Exception, RequestUrl to the INSERT in commandText"
        ]
    );
    assert!(plan.text.contains(
        "INSERT INTO dbo.Logs (Logged, Level, Message, Exception, RequestUrl) VALUES (@time, @level, @message, @Exception, @RequestUrl)"
    ));
    // After the last parameter, same indentation; the URL cut to its column size.
    assert!(plan.text.contains(
        "        <parameter name=\"@message\" layout=\"${message}\" />\n        <parameter name=\"@Exception\" layout=\"${exception:format=tostring}\" />\n        <parameter name=\"@RequestUrl\" layout=\"${substring:inner=${aspnet-request-url:IncludeQueryString=true}:length=2048}\" size=\"2048\" />\n"
    ));
    // No reminders: the package and the table are the user's business.
    assert!(plan.notes.is_empty(), "{:?}", plan.notes);
    // The result parses and now writes them; nothing else moved.
    let again = target(&plan.text, "database");
    assert!(again.present.contains(&"exception") && again.present.contains(&"url"));
    let before: Vec<&str> = src.lines().collect();
    let after: Vec<&str> = plan.text.lines().collect();
    assert_eq!(after.len(), before.len() + 2);
    assert_eq!(after[..17], before[..17]);
    assert_eq!(after[18..21], before[18..21]);
}

#[test]
fn self_closing_database_target_opens_up() {
    let src = fixture();
    let legacy = target(&src, "legacy");
    let plan = add_fields(&src, legacy.target, &["machine"]).unwrap();
    assert!(plan.text.contains(
        "commandText=\"INSERT INTO dbo.Logs (Message, MachineName) VALUES (@message, @MachineName)\">\n      <parameter name=\"@MachineName\" layout=\"${substring:inner=${machinename}:length=128}\" size=\"128\" />\n    </target>"
    ));
    assert!(crate::nlog::parse(&plan.text).is_some());
}

#[test]
fn bracketed_columns_taken_names_and_stored_procedures() {
    let src = r#"<nlog><targets>
  <target xsi:type="Database" name="db" connectionString="x">
    <commandText>insert into [log].[Entries] ([Exception], [Msg]) values (@ex, @msg)</commandText>
    <parameter name="@ex" layout="${exception}" />
    <parameter name="@msg" layout="${message}" />
  </target>
  <target xsi:type="Database" name="sp" connectionString="x" commandText="EXEC dbo.WriteLog @msg" commandType="Text">
    <parameter name="@msg" layout="${message}" />
  </target>
</targets></nlog>"#;
    let db = target(src, "db");
    // `${exception}` alone is not the full exception: offered again, as Exception2.
    assert!(!db.present.contains(&"exception"));
    let plan = add_fields(src, db.target, &["exception"]).unwrap();
    assert!(
        plan.text
            .contains("([Exception], [Msg], [Exception2]) values (@ex, @msg, @Exception2)")
    );

    let sp = target(src, "sp");
    let plan = add_fields(src, sp.target, &["trace"]).unwrap();
    assert!(plan.text.contains("<parameter name=\"@TraceId\""));
    assert!(plan.text.contains("commandText=\"EXEC dbo.WriteLog @msg\""));
    assert!(plan.notes.iter().any(|n| n.contains("stored procedure")));
}

#[test]
fn json_and_plain_layouts() {
    let src = r#"<nlog>
  <targets>
    <target xsi:type="File" name="json" fileName="a.json">
      <layout xsi:type="JsonLayout">
        <attribute name="time" layout="${longdate}" />
        <attribute name="message" layout="${message}" />
      </layout>
    </target>
    <target xsi:type="File" name="plain" fileName="a.log" layout="${longdate} ${level} ${message}" />
    <target xsi:type="Console" name="console" />
  </targets>
</nlog>"#;
    let json = target(src, "json");
    let plan = add_fields(src, json.target, &["exception", "trace"]).unwrap();
    assert!(plan.text.contains(
        "        <attribute name=\"message\" layout=\"${message}\" />\n        <attribute name=\"exception\" layout=\"${exception:format=tostring}\" />\n        <attribute name=\"traceId\" layout=\"${aspnet-traceidentifier}\" />\n      </layout>"
    ));

    let plain = target(src, "plain");
    let plan = add_fields(src, plain.target, &["machine", "exception"]).unwrap();
    assert!(plan.text.contains(
        "layout=\"${longdate} ${level} ${message} ${machinename}${onexception:inner=${newline}${exception:format=tostring}}\""
    ));

    let console = target(src, "console");
    assert!(console.present.contains(&"exception"));
    let plan = add_fields(src, console.target, &["callsite"]).unwrap();
    assert!(plan.text.contains(
        "<target xsi:type=\"Console\" layout=\"${longdate}|${level:uppercase=true}|${logger}|${message:withexception=true}|${callsite}\" name=\"console\" />"
    ));
    assert_eq!(plan.changes[0], "Wrote out NLog's default layout");
    assert!(add_fields(src, console.target, &["exception"]).is_err());
}

#[test]
fn exception_gaps_offer_a_fix_for_text_layouts() {
    let src = r#"<nlog><targets>
<target xsi:type="File" name="f" fileName="a.log" layout="${longdate}|${message}" />
<target xsi:type="Database" name="db" connectionString="x" commandText="INSERT INTO L (M) VALUES (@m)"><parameter name="@m" layout="${message}" /></target>
</targets></nlog>"#;
    let gaps = exception_gaps(src);
    assert_eq!(gaps.len(), 2);
    let fix = gaps[0].3.as_ref().unwrap();
    assert_eq!(fix.edits.len(), 1);
    let fixed = fix.apply(src);
    assert!(fixed.contains("layout=\"${longdate}|${message}${onexception:inner=${newline}${exception:format=tostring}}\""));
    assert!(gaps[1].3.is_none());
    assert!(exception_gaps(&fixed).len() == 1);
}

#[test]
fn minimal_edit_is_the_changed_middle() {
    let e = minimal_edit("abcXYZdef", "abc123def");
    assert_eq!((e.range, e.text.as_str()), (3..6, "123"));
    let e = minimal_edit("aé", "aéb");
    assert_eq!((e.range, e.text.as_str()), (3..3, "b"));
    let e = minimal_edit("same", "same");
    assert_eq!(e.range, 4..4);
}

#[test]
fn insert_statements() {
    let i = parse_insert("INSERT INTO dbo.Logs(A,B) VALUES (@a, CAST(@b AS INT))").unwrap();
    assert_eq!((i.table.as_str(), i.columns.len()), ("dbo.Logs", 2));
    assert_eq!(
        &"INSERT INTO dbo.Logs(A,B) VALUES (@a, CAST(@b AS INT))"[i.values_end..],
        ")"
    );
    assert!(parse_insert("EXEC dbo.Write @m").is_none());
}

#[test]
fn layout_element_targets_and_existing_names() {
    let src = r#"<nlog><targets>
  <target xsi:type="File" name="text" fileName="a.log">
    <layout>${longdate}|${level}|${message}</layout>
  </target>
  <target xsi:type="File" name="csv" fileName="a.csv">
    <layout xsi:type="CsvLayout"><column name="time" layout="${longdate}" /></layout>
  </target>
  <target xsi:type="Database" name="sp" connectionString="x" commandText="EXEC dbo.WriteLog @Exception, @msg">
    <parameter name="@Exception" layout="${exception:format=message}" />
    <parameter name="@msg" layout="${message}" />
  </target>
  <target xsi:type="File" name="j" fileName="a.json">
    <layout xsi:type="JsonLayout"><attribute name="exception" layout="${exception}" /></layout>
  </target>
</targets></nlog>"#;
    let labels: Vec<String> = editable(src).into_iter().map(|e| e.label).collect();
    // A typed layout (CsvLayout) is left alone.
    assert!(!labels.iter().any(|l| l.contains("csv")), "{labels:?}");
    let text = target(src, "text");
    assert!(matches!(text.shape, Shape::PlainElement { .. }));
    assert_eq!(text.present, ["time", "level", "message"]);
    let plan = add_fields(src, text.target, &["machine"]).unwrap();
    assert!(
        plan.text
            .contains("<layout>${longdate}|${level}|${message}|${machinename}</layout>")
    );
    assert!(
        plan.text
            .contains("<target xsi:type=\"File\" name=\"text\" fileName=\"a.log\">\n")
    );
    // An existing @Exception parameter: the new one gets another name.
    let sp = target(src, "sp");
    let plan = add_fields(src, sp.target, &["exception"]).unwrap();
    assert!(
        plan.text.contains("<parameter name=\"@Exception2\""),
        "{}",
        plan.text
    );
    let j = target(src, "j");
    let plan = add_fields(src, j.target, &["exception"]).unwrap();
    assert!(plan.text.contains("<attribute name=\"exception2\""));
    // Any `${exception…}` counts as writing exceptions for the Health note.
    let gaps: Vec<String> = exception_gaps(src).into_iter().map(|g| g.2).collect();
    assert_eq!(gaps, ["\u{201c}text\u{201d} (File)"]);
}

#[test]
fn switch_a_database_column_off_and_back_on() {
    let src = fixture();
    let db = target(&src, "database");
    let off = set_enabled(&src, db.target, "@level", false).unwrap();
    assert!(
        off.text
            .contains("<!-- off: <parameter name=\"@level\" layout=\"${level}\" /> -->")
    );
    assert!(
        off.text
            .contains("VALUES (@time, NULL /*@level*/, @message)")
    );
    assert_eq!(
        off.changes,
        [
            "Switched @level off (kept in a comment)",
            "commandText writes NULL instead of @level"
        ]
    );
    // Listed as off, no longer as a column; still counts as present.
    let db_off = target(&off.text, "database");
    assert_eq!(db_off.off.len(), 1);
    assert_eq!(
        (db_off.off[0].name.as_str(), db_off.off[0].layout.as_str()),
        ("@level", "${level}")
    );
    assert!(!db_off.columns.iter().any(|c| c.0 == "@level"));
    assert!(db_off.present.contains(&"level"));
    // Back on: byte for byte what it was.
    let on = set_enabled(&off.text, db_off.target, "level", true).unwrap();
    assert_eq!(on.text, src);
    // Adding a field whose name is switched off gets another name.
    let src2 = r#"<nlog><targets><target xsi:type="Database" name="db" connectionString="x" commandText="INSERT INTO L (M, Exception) VALUES (@m, @Exception)">
  <parameter name="@m" layout="${message}" />
  <parameter name="@Exception" layout="${exception:format=tostring}" />
</target></targets></nlog>"#;
    let t = target(src2, "db").target;
    let off = set_enabled(src2, t, "@Exception", false).unwrap();
    // `@Exception2`-style names are left alone by the switch.
    let added = add(
        &off.text,
        t,
        &[custom_field("Exception", "${exception:format=type}", None).unwrap()],
    )
    .unwrap();
    assert!(added.text.contains("<parameter name=\"@Exception2\""));
    assert!(
        added
            .text
            .contains("(M, Exception, Exception2) VALUES (@m, NULL /*@Exception*/, @Exception2)")
    );
    let back = set_enabled(&added.text, t, "@Exception", true).unwrap();
    assert!(back.text.contains("VALUES (@m, @Exception, @Exception2)"));
}

#[test]
fn switch_a_json_property() {
    let src = r#"<nlog><targets><target xsi:type="File" name="j" fileName="a.json">
  <layout xsi:type="JsonLayout">
    <attribute name="time" layout="${longdate}" />
    <attribute name="exception" layout="${exception:format=tostring}" />
  </layout>
</target></targets></nlog>"#;
    let j = target(src, "j");
    let off = set_enabled(src, j.target, "exception", false).unwrap();
    assert!(off.text.contains(
        "<!-- off: <attribute name=\"exception\" layout=\"${exception:format=tostring}\" /> -->"
    ));
    // Off: the Health note counts it as not written.
    assert_eq!(exception_gaps(&off.text).len(), 1);
    assert_eq!(
        set_enabled(&off.text, j.target, "exception", true)
            .unwrap()
            .text,
        src
    );
    // Plain layouts are not switched.
    let plain = r#"<nlog><targets><target xsi:type="File" name="p" fileName="a" layout="${message}" /></targets></nlog>"#;
    assert!(set_enabled(plain, 0, "message", false).is_err());
}

#[test]
fn custom_fields() {
    let src = fixture();
    let db = target(&src, "database");
    let f = custom_field("@OrderId", "${event-properties:item=OrderId}", None).unwrap();
    let g = custom_field(
        "Tenant",
        "${aspnet-request-headers:HeaderNames=X-Tenant:ValuesOnly=true}",
        Some(64),
    )
    .unwrap();
    let plan = add(&src, db.target, &[f, g]).unwrap();
    assert!(
        plan.text.contains(
            "<parameter name=\"@OrderId\" layout=\"${event-properties:item=OrderId}\" />"
        )
    );
    assert!(plan.text.contains(
        "<parameter name=\"@Tenant\" layout=\"${substring:inner=${aspnet-request-headers:HeaderNames=X-Tenant:ValuesOnly=true}:length=64}\" size=\"64\" />"
    ));
    assert!(plan.text.contains("(Logged, Level, Message, OrderId, Tenant) VALUES (@time, @level, @message, @OrderId, @Tenant)"));
    // Names and layouts are checked.
    assert!(custom_field("Order Id", "${x}", None).is_err());
    assert!(custom_field("Ok", " ", None).is_err());
    assert!(custom_field("Ok", "${a}--${b}", None).is_err());
    // A JSON property keeps the name as typed.
    let json = r#"<nlog><targets><target xsi:type="File" name="j" fileName="a"><layout xsi:type="JsonLayout"><attribute name="m" layout="${message}" /></layout></target></targets></nlog>"#;
    let plan = add(
        json,
        0,
        &[custom_field("orderId", "${event-properties:item=OrderId}", None).unwrap()],
    )
    .unwrap();
    assert!(
        plan.text
            .contains("<attribute name=\"orderId\" layout=\"${event-properties:item=OrderId}\" />")
    );
}
