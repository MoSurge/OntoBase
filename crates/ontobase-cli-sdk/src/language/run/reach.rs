use super::*;

/// Each depth is a fixed inner join on the same authorized ontology relation as
/// MATCH. The join intersects all hop intervals and carries every witness.
pub(super) async fn scan_paths(
    session: &QuerySession,
    plan: &Plan,
    reach: &Reach,
    share: usize,
    budget: &mut Budget,
) -> Result<Vec<Raw>> {
    if usize::from(reach.max) > session.max_traversal_depth() {
        return Err(LanguageError::budget(budget.d, "path depth"));
    }
    let positive = usize::from(reach.max) + 1 - usize::from(reach.min.max(1));
    let labels = &plan.patterns[..reach.index];
    let zero_probes = if reach.min > 0 {
        0
    } else if labels.is_empty() {
        reach.declared.len().saturating_mul(2)
    } else {
        1
    };
    let shares = share
        .saturating_mul(positive.saturating_add(zero_probes))
        .max(1);
    let edge = plan.patterns[reach.index];
    let mut rows = Vec::new();
    if reach.min == 0 {
        let raw = plan.constants[&reach.anchor];
        let compatible = reach
            .endpoints
            .iter()
            .all(|n| plan.constants.get(n).is_none_or(|v| *v == raw));
        if compatible {
            let node = NodeId::from_be_bytes(raw.to_be_bytes())
                .map_err(|_| LanguageError::internal(budget.d))?;
            let value = EncodedValue::node(node);
            let mut witnesses = if labels.is_empty() {
                // Knowing an identifier alone is insufficient, even for *0..0.
                // An incoming OR outgoing authorized statement witnesses existence.
                let mut result = Vec::new();
                for &predicate in &reach.declared {
                    for (subject, object) in [
                        (Slot::Param(0), Slot::Var(2)),
                        (Slot::Var(2), Slot::Param(0)),
                    ] {
                        result.extend(
                            scan(
                                session,
                                &[Pattern {
                                    subject,
                                    predicate,
                                    object,
                                }],
                                &[value],
                                shares,
                                budget,
                            )
                            .await?,
                        );
                    }
                }
                result
            } else {
                let constraints = labels
                    .iter()
                    .map(|p| Pattern {
                        subject: Slot::Param(0),
                        ..*p
                    })
                    .collect::<Vec<_>>();
                scan(session, &constraints, &[value], shares, budget).await?
            };
            for row in &mut witnesses {
                row.vars.clear();
                for endpoint in reach.endpoints {
                    row.vars.insert(endpoint, value);
                }
            }
            rows.extend(witnesses);
        }
    }
    for depth in reach.min.max(1)..=reach.max {
        let mut atoms = labels.to_vec();
        let mut source = edge.subject;
        for hop in 1..=depth {
            // Only the two endpoint nodes are bound by this language form.
            let target = if hop == depth {
                edge.object
            } else {
                Slot::Var(2 + hop)
            };
            atoms.push(Pattern {
                subject: source,
                predicate: edge.predicate,
                object: target,
            });
            source = target;
        }
        rows.extend(scan(session, &atoms, &plan.params, shares, budget).await?);
    }
    normalize(rows, plan, reach, budget)
}

/// Project existential reachability onto endpoint pairs. At a change of
/// evidence emit a new half-open slice with an actually live proof.
fn normalize(rows: Vec<Raw>, plan: &Plan, reach: &Reach, budget: &mut Budget) -> Result<Vec<Raw>> {
    let mut groups = BTreeMap::<[u64; 2], Vec<Raw>>::new();
    for row in rows {
        budget.visit(1)?;
        budget.hold(96)?;
        let [a, b] = reach.endpoints;
        let key = [
            row.element(ElementRef::Node(a), plan, budget.d)?,
            row.element(ElementRef::Node(b), plan, budget.d)?,
        ];
        groups.entry(key).or_default().push(row);
    }
    let mut output = Vec::new();
    for mut group in groups.into_values() {
        // A deterministic witness for overlapping paths, independent of scan order.
        group.sort_unstable_by(|a, b| {
            (a.trust, &a.evidence, a.start, a.end).cmp(&(b.trust, &b.evidence, b.start, b.end))
        });
        let mut events = BTreeMap::<i64, Vec<(bool, usize)>>::new();
        for (id, row) in group.iter().enumerate() {
            budget.hold(160)?;
            events.entry(row.start).or_default().push((true, id));
            if let Some(end) = row.end {
                events.entry(end).or_default().push((false, id));
            }
        }
        let mut active = BTreeSet::new();
        let mut events = events.into_iter().peekable();
        let mut last = None;
        while let Some((start, changes)) = events.next() {
            budget.visit(changes.len())?;
            for (insert, id) in changes {
                if insert {
                    active.insert(id);
                } else {
                    active.remove(&id);
                }
            }
            let end = events.peek().map(|(t, _)| *t);
            let selected = active.first().copied();
            if let Some(id) = selected {
                if last == selected {
                    let row: &mut Raw = output
                        .last_mut()
                        .ok_or_else(|| LanguageError::internal(budget.d))?;
                    row.end = end;
                } else {
                    let row = &group[id];
                    budget.hold(256 + row.vars.len() * 96 + row.evidence.len() * 32)?;
                    output.push(Raw {
                        vars: row.vars.clone(),
                        evidence: row.evidence.clone(),
                        trust: row.trust,
                        start,
                        end,
                    });
                }
            }
            last = selected;
        }
    }
    Ok(output)
}
