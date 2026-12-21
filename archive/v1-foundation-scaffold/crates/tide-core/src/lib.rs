//! Platform-independent application policy and domain primitives.

/// Execution is deliberately restricted to simulation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExecutionMode {
    #[default]
    Paper,
}

impl ExecutionMode {
    #[must_use]
    pub const fn is_paper_only(self) -> bool {
        matches!(self, Self::Paper)
    }
}

#[cfg(test)]
mod tests {
    use super::ExecutionMode;

    #[test]
    fn default_execution_mode_is_paper_only() {
        let mode = ExecutionMode::default();
        assert_eq!(mode, ExecutionMode::Paper);
        assert!(mode.is_paper_only());
    }

    #[test]
    fn paper_mode_cannot_represent_real_execution() {
        assert!(ExecutionMode::Paper.is_paper_only());
    }
}
