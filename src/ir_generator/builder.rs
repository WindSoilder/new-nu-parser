//! AST-independent construction and structural validation of Nushell IR.

use nu_protocol::{
    RegId, Span,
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

    pub fn here(&self) -> usize {
        self.block.instructions.len()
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
        self.push(instruction, span)?;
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
