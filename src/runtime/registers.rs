//! Reuse temporary registers in straight-line scalar executable bodies.

use nu_protocol::{
    RegId,
    ir::{Instruction, IrBlock, Literal},
};
use std::{cmp::Reverse, collections::BinaryHeap};

// A single operand visitor is shared by lifetime analysis and rewriting. Reject
// anything with control flow, hidden registers, streams or deferred execution.
fn operands(instruction: &mut Instruction) -> Option<[Option<&mut RegId>; 2]> {
    Some(match instruction {
        Instruction::LoadVariable { dst, .. } | Instruction::TakeVariable { dst, .. } => {
            [Some(dst), None]
        }
        Instruction::LoadLiteral { dst, lit }
            if matches!(lit, Literal::Bool(_) | Literal::Int(_) | Literal::Float(_)) =>
        {
            [Some(dst), None]
        }
        Instruction::BinaryOp { lhs_dst, rhs, .. } => [Some(lhs_dst), Some(rhs)],
        Instruction::Collect { src_dst } | Instruction::Span { src_dst } => [Some(src_dst), None],
        Instruction::Return { src } => [Some(src), None],
        _ => return None,
    })
}

pub(super) fn compact(ir: &mut IrBlock) -> Result<(), String> {
    if ir.register_count <= 2 {
        return Ok(());
    }
    let mut intervals = vec![(usize::MAX, 0); ir.register_count as usize];
    let last = ir.instructions.len().saturating_sub(1);
    for (index, instruction) in ir.instructions.iter_mut().enumerate() {
        if matches!(instruction, Instruction::Return { .. }) && index != last {
            return Ok(());
        }
        let Some(registers) = operands(instruction) else {
            return Ok(());
        };
        for reg in registers.into_iter().flatten() {
            let interval = &mut intervals[reg.get() as usize];
            interval.0 = interval.0.min(index);
            interval.1 = index;
        }
    }
    let mut ordered: Vec<_> = intervals
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, (first, _))| *first != usize::MAX)
        .map(|(reg, &(first, last))| (first, last, reg))
        .collect();
    ordered.sort_unstable();
    let mut mapping = vec![RegId::new(0); intervals.len()];
    let mut active = BinaryHeap::<Reverse<(usize, u32)>>::new();
    let mut available = vec![];
    let mut count = 1;
    for (first, last, reg) in ordered {
        // Strict inequality keeps all simultaneous operands distinct, even a
        // destination written by the instruction that consumes another value.
        while active.peek().is_some_and(|Reverse((end, _))| *end < first) {
            if let Some(Reverse((_, slot))) = active.pop() {
                available.push(slot);
            }
        }
        let slot = available.pop().unwrap_or_else(|| {
            let slot = count;
            count += 1;
            slot
        });
        mapping[reg] = RegId::new(slot);
        active.push(Reverse((last, slot)));
    }
    if count >= ir.register_count {
        return Ok(());
    }
    for instruction in &mut ir.instructions {
        if let Some(registers) = operands(instruction) {
            for reg in registers.into_iter().flatten() {
                *reg = mapping[reg.get() as usize];
            }
        }
    }
    ir.register_count = count;
    crate::ir_generator::builder::validate(ir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{
        Span,
        ast::{Math, Operator},
        engine::ScopeBindings,
        ir::ScopeRegion,
    };
    use std::sync::Arc;

    fn fixture() -> IrBlock {
        let reg = RegId::new;
        let instructions = vec![
            Instruction::LoadLiteral {
                dst: reg(1),
                lit: Literal::Int(2),
            },
            Instruction::LoadLiteral {
                dst: reg(2),
                lit: Literal::Int(3),
            },
            Instruction::BinaryOp {
                lhs_dst: reg(1),
                op: Operator::Math(Math::Add),
                rhs: reg(2),
            },
            Instruction::LoadLiteral {
                dst: reg(3),
                lit: Literal::Int(4),
            },
            Instruction::LoadLiteral {
                dst: reg(4),
                lit: Literal::Int(5),
            },
            Instruction::BinaryOp {
                lhs_dst: reg(3),
                op: Operator::Math(Math::Add),
                rhs: reg(4),
            },
            Instruction::BinaryOp {
                lhs_dst: reg(1),
                op: Operator::Math(Math::Multiply),
                rhs: reg(3),
            },
            Instruction::Return { src: reg(1) },
        ];
        let spans = (0..instructions.len())
            .map(|i| Span::new(i, i + 1))
            .collect();
        let comments = (0..instructions.len())
            .map(|i| i.to_string().into_boxed_str())
            .collect();
        IrBlock {
            instructions,
            spans,
            comments,
            data: Arc::from(&b"data"[..]),
            register_count: 5,
            file_count: 0,
            scope_regions: vec![ScopeRegion {
                start: 1,
                end: 7,
                bindings: Arc::new(ScopeBindings::default()),
            }],
        }
    }

    #[test]
    fn compaction_preserves_metadata_and_overlapping_lifetimes() {
        let mut ir = fixture();
        let original = ir.clone();
        compact(&mut ir).unwrap();
        assert_eq!(ir.register_count, 4);
        assert_eq!(ir.spans, original.spans);
        assert_eq!(ir.comments, original.comments);
        assert_eq!(ir.data, original.data);
        assert_eq!(ir.instructions.len(), original.instructions.len());
        assert_eq!(ir.scope_regions[0].start, original.scope_regions[0].start);
        assert_eq!(ir.scope_regions[0].end, original.scope_regions[0].end);
        assert!(Arc::ptr_eq(
            &ir.scope_regions[0].bindings,
            &original.scope_regions[0].bindings
        ));
        for instruction in &ir.instructions {
            if let Instruction::BinaryOp { lhs_dst, rhs, .. } = instruction {
                assert_ne!(lhs_dst, rhs);
            }
        }
        let once = format!("{ir:?}");
        compact(&mut ir).unwrap();
        assert_eq!(format!("{ir:?}"), once);
    }

    #[test]
    fn unsupported_instructions_leave_the_entire_block_unchanged() {
        use nu_protocol::{DeclId, ast::RangeInclusion};
        for unsupported in [
            Instruction::Jump { index: 7 },
            Instruction::Call {
                decl_id: DeclId::new(0),
                src_dst: RegId::new(3),
            },
            Instruction::LoadLiteral {
                dst: RegId::new(3),
                lit: Literal::Range {
                    start: RegId::new(1),
                    step: RegId::new(2),
                    end: RegId::new(4),
                    inclusion: RangeInclusion::Inclusive,
                },
            },
            Instruction::Return { src: RegId::new(1) },
        ] {
            let mut ir = fixture();
            ir.instructions[5] = unsupported;
            let before = format!("{ir:?}");
            compact(&mut ir).unwrap();
            assert_eq!(format!("{ir:?}"), before);
        }
    }
}
