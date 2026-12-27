//! AST-independent construction and structural validation of Nushell IR.

use nu_protocol::{
    RegId, Span, VarId,
    ir::{DataSlice, Instruction, IrBlock, Literal, RedirectMode},
};

/// A forward or backward branch destination, resolved when construction finishes.
#[derive(Clone, Copy, Debug)]
pub struct LabelId(usize);

/// Builds the public Nushell IR representation without an upstream expression tree.
///
/// Registers are allocated monotonically for now. Register zero is always the
/// incoming pipeline; all temporary registers must be requested from this builder.
#[derive(Clone)]
pub struct IrBlockBuilder {
    block: IrBlock,
    data: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, LabelId)>,
    // Conservative barriers for tail removal; no per-statement label/scope scan.
    max_branch_target: Option<usize>,
    max_scope_end: usize,
}

impl Default for IrBlockBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl IrBlockBuilder {
    pub fn new() -> Self {
        Self {
            block: IrBlock {
                instructions: vec![],
                spans: vec![],
                comments: vec![],
                data: Default::default(),
                register_count: 1,
                file_count: 0,
                scope_regions: vec![],
            },
            data: vec![],
            labels: vec![],
            fixups: vec![],
            max_branch_target: None,
            max_scope_end: 0,
        }
    }

    pub fn next_register(&mut self) -> Result<RegId, String> {
        let register = RegId::new(self.block.register_count);
        self.block.register_count = self
            .block
            .register_count
            .checked_add(1)
            .ok_or("IR register limit exceeded")?;
        Ok(register)
    }

    pub fn data(&mut self, bytes: impl AsRef<[u8]>) -> Result<DataSlice, String> {
        let bytes = bytes.as_ref();
        let start = u32::try_from(self.data.len()).map_err(|_| "IR data limit exceeded")?;
        let len = u32::try_from(bytes.len()).map_err(|_| "IR data limit exceeded")?;
        start.checked_add(len).ok_or("IR data limit exceeded")?;
        self.data.extend_from_slice(bytes);
        Ok(DataSlice { start, len })
    }

    pub fn push(&mut self, instruction: Instruction, span: Span) -> Result<(), String> {
        let target = instruction.branch_target();
        self.push_instruction(instruction, span)?;
        if let Some(target) = target {
            self.record_branch_target(target);
        }
        Ok(())
    }

    fn push_instruction(&mut self, instruction: Instruction, span: Span) -> Result<(), String> {
        validate_operands(
            &instruction,
            self.block.register_count,
            self.data.len(),
            self.block.file_count,
        )?;
        self.block.instructions.push(instruction);
        self.block.spans.push(span);
        self.block.comments.push("".into());
        Ok(())
    }

    fn record_branch_target(&mut self, target: usize) {
        self.max_branch_target = Some(self.max_branch_target.map_or(target, |max| max.max(target)));
    }

    /// Discard a statement result, omitting work when every path loads nothing.
    ///
    /// A branch can bypass the trailing load and arrive at the drain with a real
    /// value or stream. Keep that drain, including its error and exit handling.
    /// Only the untargeted tail can be removed, so earlier fixup indexes do not move.
    pub fn drain_statement(&mut self, src: RegId, span: Span) -> Result<(), String> {
        let len = self.here();
        let loads_nothing = matches!(
            self.block.instructions.last(),
            Some(Instruction::LoadLiteral {
                dst,
                lit: Literal::Nothing | Literal::Empty,
            }) if *dst == src
        );
        let is_target = |index| self.max_branch_target.is_some_and(|max| max >= index);
        if !loads_nothing || is_target(len) {
            return self.push(Instruction::Drain { src }, span);
        }
        let load = len - 1;
        if !is_target(load)
            && self
                .block
                .comments
                .last()
                .is_some_and(|comment| comment.is_empty())
            && self.max_scope_end <= load
        {
            self.block.instructions.pop();
            self.block.spans.pop();
            self.block.comments.pop();
        }
        Ok(())
    }

    pub fn here(&self) -> usize {
        self.block.instructions.len()
    }

    /// Move the single read of a variable that will immediately be overwritten.
    /// Only transparent value instructions are accepted: no calls, branches,
    /// deferred code, variable writes or hidden readers can precede the store.
    pub(crate) fn take_assignment_variable_since(&mut self, start: usize, target: VarId) {
        let Some(instructions) = self.block.instructions.get_mut(start..) else {
            return;
        };
        let mut read = None;
        for (index, instruction) in instructions.iter().enumerate() {
            match instruction {
                Instruction::LoadVariable {
                    var_id,
                    preserve_origin: false,
                    ..
                } => {
                    if *var_id == target && read.replace(index).is_some() {
                        return;
                    }
                }
                Instruction::LoadLiteral { lit, .. } => match lit {
                    Literal::Bool(_)
                    | Literal::Int(_)
                    | Literal::Float(_)
                    | Literal::Filesize(_)
                    | Literal::Duration(_)
                    | Literal::Binary(_)
                    | Literal::String(_)
                    | Literal::RawString(_)
                    | Literal::Date(_)
                    | Literal::Nothing
                    | Literal::List { .. }
                    | Literal::Record { .. } => {}
                    _ => return,
                },
                Instruction::BinaryOp { .. }
                | Instruction::Collect { .. }
                | Instruction::Span { .. }
                | Instruction::ListPush { .. }
                | Instruction::ListSpread { .. }
                | Instruction::RecordInsert { .. }
                | Instruction::RecordSpread { .. } => {}
                _ => return,
            }
        }
        if let Some(index) = read
            && let Instruction::LoadVariable { dst, var_id, .. } = instructions[index]
        {
            // Runtime retains cloning for handlers, top-level stacks and debugging.
            instructions[index] = Instruction::TakeVariable { dst, var_id };
        }
    }

    pub fn label(&mut self) -> LabelId {
        let label = LabelId(self.labels.len());
        self.labels.push(None);
        label
    }

    pub fn set_label(&mut self, label: LabelId) -> Result<(), String> {
        let here = self.here();
        let entry = self.labels.get_mut(label.0).ok_or("Unknown IR label")?;
        if entry.replace(here).is_some() {
            return Err("IR label was set twice".into());
        }
        self.record_branch_target(here);
        Ok(())
    }

    /// Emit any branching instruction; its placeholder target is replaced at finish.
    pub fn branch(
        &mut self,
        instruction: Instruction,
        label: LabelId,
        span: Span,
    ) -> Result<(), String> {
        if instruction.branch_target().is_none() {
            return Err("Instruction is not a branch".into());
        }
        let index = self.here();
        // This instruction's numeric destination is a placeholder. Its actual
        // target becomes a removal barrier when set_label resolves the label.
        self.push_instruction(instruction, span)?;
        self.fixups.push((index, label));
        Ok(())
    }

    /// Allocate a numbered redirection file slot. Source-file IDs are unrelated.
    pub fn next_file(&mut self) -> Result<u32, String> {
        let file = self.block.file_count;
        self.block.file_count = file.checked_add(1).ok_or("IR file limit exceeded")?;
        Ok(file)
    }

    pub fn record_scope(
        &mut self,
        start: usize,
        bindings: std::sync::Arc<nu_protocol::engine::ScopeBindings>,
    ) {
        self.max_scope_end = self.max_scope_end.max(self.here());
        self.block.scope_regions.push(nu_protocol::ir::ScopeRegion {
            start,
            end: self.here(),
            bindings,
        });
    }

    pub fn ir(&self) -> &IrBlock {
        &self.block
    }

    pub fn finish(mut self) -> Result<IrBlock, String> {
        for (index, label) in self.fixups {
            let target = self
                .labels
                .get(label.0)
                .copied()
                .flatten()
                .ok_or("Unresolved IR label")?;
            self.block.instructions[index]
                .set_branch_target(target)
                .map_err(|_| "Invalid IR branch fixup")?;
        }
        self.block.data = self.data.into();
        validate(&self.block)?;
        Ok(self.block)
    }
}

/// Check bounds and per-instruction metadata before handing a block to the evaluator.
/// This does not replace the compiler's control-flow or variable-scope analysis.
pub fn validate(block: &IrBlock) -> Result<(), String> {
    if block.register_count == 0 {
        return Err("IR requires an input register".into());
    }
    if block.instructions.len() != block.spans.len()
        || block.instructions.len() != block.comments.len()
    {
        return Err("IR instruction metadata lengths differ".into());
    }
    if !matches!(
        block.instructions.last(),
        Some(Instruction::Return { .. } | Instruction::ReturnEarly { .. })
    ) {
        return Err("IR block must end with a return".into());
    }
    for instruction in &block.instructions {
        validate_operands(
            instruction,
            block.register_count,
            block.data.len(),
            block.file_count,
        )?;
        if instruction
            .branch_target()
            .is_some_and(|target| target >= block.instructions.len())
        {
            return Err("IR branch target is out of bounds".into());
        }
    }
    for region in &block.scope_regions {
        if region.start > region.end || region.end > block.instructions.len() {
            return Err("IR scope region is out of bounds".into());
        }
    }
    Ok(())
}

fn validate_operands(
    instruction: &Instruction,
    register_count: u32,
    data_len: usize,
    file_count: u32,
) -> Result<(), String> {
    let reg = |reg: RegId| {
        if reg.get() < register_count {
            Ok(())
        } else {
            Err("IR register is out of bounds".to_string())
        }
    };
    let regs = |items: &[RegId]| items.iter().try_for_each(|r| reg(*r));
    let data = |slice: DataSlice| {
        let end = slice
            .start
            .checked_add(slice.len)
            .ok_or("IR data slice overflow")?;
        if end as usize <= data_len {
            Ok(())
        } else {
            Err("IR data slice is out of bounds".to_string())
        }
    };
    let file = |number: u32| {
        if number < file_count {
            Ok(())
        } else {
            Err("IR file slot is out of bounds".to_string())
        }
    };
    if let Some(output) = instruction.output_register() {
        reg(output)?;
    }
    match instruction {
        Instruction::LoadLiteral { lit, .. } => match lit {
            Literal::Range {
                start, step, end, ..
            } => regs(&[*start, *step, *end]),
            Literal::Binary(val)
            | Literal::String(val)
            | Literal::RawString(val)
            | Literal::Filepath { val, .. }
            | Literal::Directory { val, .. }
            | Literal::GlobPattern { val, .. } => data(*val),
            _ => Ok(()),
        },
        Instruction::Move { src, .. }
        | Instruction::Clone { src, .. }
        | Instruction::Drop { src }
        | Instruction::Drain { src }
        | Instruction::DrainIfEnd { src }
        | Instruction::StoreVariable { src, .. }
        | Instruction::PushPositional { src }
        | Instruction::AppendRest { src }
        | Instruction::CheckErrRedirected { src }
        | Instruction::Match { src, .. }
        | Instruction::Destructure { src, .. }
        | Instruction::CheckMatchGuard { src }
        | Instruction::Return { src }
        | Instruction::ReturnEarly { src } => reg(*src),
        Instruction::StoreEnv { key, src } => {
            data(*key)?;
            reg(*src)
        }
        Instruction::LoadEnv { key, .. } | Instruction::LoadEnvOpt { key, .. } => data(*key),
        Instruction::PushFlag { name } | Instruction::PushParserInfo { name, .. } => data(*name),
        Instruction::PushShortFlag { short } => data(*short),
        Instruction::PushNamed { name, src, .. } => {
            data(*name)?;
            reg(*src)
        }
        Instruction::PushShortNamed { short, src } => {
            data(*short)?;
            reg(*src)
        }
        Instruction::OpenFile { file_num, path, .. } => {
            file(*file_num)?;
            reg(*path)
        }
        Instruction::WriteFile { file_num, src } => {
            file(*file_num)?;
            reg(*src)
        }
        Instruction::CloseFile { file_num } => file(*file_num),
        Instruction::RedirectOut {
            mode: RedirectMode::File { file_num },
        }
        | Instruction::RedirectErr {
            mode: RedirectMode::File { file_num },
        } => file(*file_num),
        Instruction::StringAppend { val, .. } => reg(*val),
        Instruction::ListPush { item, .. } => reg(*item),
        Instruction::ListSpread { items, .. } | Instruction::RecordSpread { items, .. } => {
            reg(*items)
        }
        Instruction::RecordInsert { key, val, .. } => regs(&[*key, *val]),
        Instruction::BinaryOp { rhs, .. } | Instruction::UpdateVarBinaryOp { rhs, .. } => reg(*rhs),
        Instruction::FollowCellPath { path, .. } => reg(*path),
        Instruction::CloneCellPath { src, path, .. } => regs(&[*src, *path]),
        Instruction::UpsertCellPath {
            path, new_value, ..
        } => regs(&[*path, *new_value]),
        Instruction::UpdateVarCellPath {
            cell_path,
            new_value,
            ..
        } => regs(&[*cell_path, *new_value]),
        Instruction::BranchIf { cond, .. } => reg(*cond),
        Instruction::BranchIfEmpty { src, .. } => reg(*src),
        Instruction::Iterate { stream, .. } => reg(*stream),
        Instruction::OnErrorInto { dst, .. } | Instruction::FinallyInto { dst, .. } => reg(*dst),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: RegId = RegId::new(0);

    fn load_empty(builder: &mut IrBlockBuilder) {
        builder
            .push(
                Instruction::LoadLiteral {
                    dst: OUTPUT,
                    lit: Literal::Empty,
                },
                Span::unknown(),
            )
            .unwrap();
    }

    fn finish(mut builder: IrBlockBuilder) -> IrBlock {
        builder
            .push(Instruction::Return { src: OUTPUT }, Span::unknown())
            .unwrap();
        builder.finish().unwrap()
    }

    #[test]
    fn statement_discard_removes_only_an_untargeted_empty_tail() {
        for lit in [Literal::Empty, Literal::Nothing] {
            let mut builder = IrBlockBuilder::new();
            builder
                .push(
                    Instruction::LoadLiteral { dst: OUTPUT, lit },
                    Span::unknown(),
                )
                .unwrap();
            builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
            let ir = finish(builder);
            assert_eq!(ir.instructions.len(), 1);
            assert_eq!(ir.spans.len(), 1);
            assert_eq!(ir.comments.len(), 1);
        }

        let mut builder = IrBlockBuilder::new();
        builder
            .push(
                Instruction::LoadLiteral {
                    dst: OUTPUT,
                    lit: Literal::Int(1),
                },
                Span::unknown(),
            )
            .unwrap();
        builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
        assert!(matches!(
            finish(builder).instructions[1],
            Instruction::Drain { .. }
        ));
    }

    #[test]
    fn a_branch_to_the_discard_keeps_the_drain_and_fixup() {
        let mut builder = IrBlockBuilder::new();
        let drain = builder.label();
        builder
            .branch(Instruction::Jump { index: 0 }, drain, Span::unknown())
            .unwrap();
        load_empty(&mut builder);
        builder.set_label(drain).unwrap();
        builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
        let ir = finish(builder);
        assert!(matches!(ir.instructions[0], Instruction::Jump { index: 2 }));
        assert!(matches!(ir.instructions[2], Instruction::Drain { .. }));
    }

    #[test]
    fn a_branch_to_the_empty_load_keeps_the_load() {
        let mut builder = IrBlockBuilder::new();
        let load = builder.label();
        builder
            .branch(Instruction::Jump { index: 0 }, load, Span::unknown())
            .unwrap();
        builder.set_label(load).unwrap();
        load_empty(&mut builder);
        builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
        let ir = finish(builder);
        assert_eq!(ir.instructions.len(), 3);
        assert!(matches!(ir.instructions[0], Instruction::Jump { index: 1 }));
        assert!(matches!(
            ir.instructions[1],
            Instruction::LoadLiteral { .. }
        ));
    }

    #[test]
    fn direct_numeric_branches_also_protect_the_discard() {
        let mut builder = IrBlockBuilder::new();
        builder
            .push(Instruction::Jump { index: 2 }, Span::unknown())
            .unwrap();
        load_empty(&mut builder);
        builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
        assert!(matches!(
            finish(builder).instructions[2],
            Instruction::Drain { .. }
        ));
    }

    #[test]
    fn an_empty_load_into_another_register_does_not_remove_the_drain() {
        let mut builder = IrBlockBuilder::new();
        let other = builder.next_register().unwrap();
        load_empty(&mut builder);
        builder.drain_statement(other, Span::unknown()).unwrap();
        assert!(
            matches!(finish(builder).instructions[1], Instruction::Drain { src } if src == other)
        );
    }

    #[test]
    fn empty_loads_with_comments_or_scope_boundaries_are_preserved() {
        let mut builder = IrBlockBuilder::new();
        load_empty(&mut builder);
        builder.block.comments[0] = "statement annotation".into();
        builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
        let ir = finish(builder);
        assert_eq!(ir.instructions.len(), 2);
        assert_eq!(ir.comments[0].as_ref(), "statement annotation");

        let mut builder = IrBlockBuilder::new();
        load_empty(&mut builder);
        builder.record_scope(0, Default::default());
        builder.drain_statement(OUTPUT, Span::unknown()).unwrap();
        let ir = finish(builder);
        assert_eq!(ir.instructions.len(), 2);
        assert_eq!(ir.scope_regions[0].end, 1);
    }
}
