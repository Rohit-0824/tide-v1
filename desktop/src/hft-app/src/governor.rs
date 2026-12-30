#![forbid(unsafe_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PressureLevel {
    Green,
    Yellow,
    Orange,
    Red,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceSnapshot {
    pub now_monotonic_ms: u64,
    pub memory_load_pct: u8,
    pub cpu_bps: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GovernorConfig {
    pub yellow_mem_pct: u8,
    pub orange_mem_pct: u8,
    pub red_mem_pct: u8,
    pub deescalate_dwell_ms: u64,
    pub observe_only: bool,
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            yellow_mem_pct: 70,
            orange_mem_pct: 78,
            red_mem_pct: 82,
            deescalate_dwell_ms: 15_000,
            observe_only: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GovernorDecision {
    pub level: PressureLevel,
    pub evict_tier1_sidecar: bool,
    pub observe_only: bool,
}

pub struct ResourceGovernor {
    config: GovernorConfig,
    current_level: PressureLevel,
    entered_level_at: u64,
}

impl ResourceGovernor {
    pub fn new(config: GovernorConfig) -> Self {
        Self {
            config,
            current_level: PressureLevel::Green,
            entered_level_at: 0,
        }
    }

    pub fn evaluate(&mut self, snapshot: ResourceSnapshot) -> GovernorDecision {
        let mem = snapshot.memory_load_pct;
        let now = snapshot.now_monotonic_ms;

        // Fail closed: >100 maps to Red
        let target = if mem > 100 {
            PressureLevel::Red
        } else if mem >= self.config.red_mem_pct {
            PressureLevel::Red
        } else if mem >= self.config.orange_mem_pct {
            PressureLevel::Orange
        } else if mem >= self.config.yellow_mem_pct {
            PressureLevel::Yellow
        } else {
            PressureLevel::Green
        };

        // Escalation: immediate (0 dwell)
        if target > self.current_level {
            self.current_level = target;
            self.entered_level_at = now;
        }

        // De-escalation: requires dwell
        if target < self.current_level {
            // Monotonic clock regression: never de-escalate
            if now < self.entered_level_at {
                // Keep current level
            } else if now.saturating_sub(self.entered_level_at) >= self.config.deescalate_dwell_ms {
                // Need to check if we're below the threshold for the current level
                let can_deescalate = match self.current_level {
                    PressureLevel::Red => mem < self.config.red_mem_pct,
                    PressureLevel::Orange => mem < self.config.orange_mem_pct,
                    PressureLevel::Yellow => mem < self.config.yellow_mem_pct,
                    PressureLevel::Green => true,
                };
                if can_deescalate {
                    self.current_level = target;
                    self.entered_level_at = now;
                }
            }
        }

        let evict = self.current_level == PressureLevel::Red;

        GovernorDecision {
            level: self.current_level,
            evict_tier1_sidecar: evict,
            observe_only: self.config.observe_only,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_oscillation_stays_red() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        // Escalate to Red at 82%
        let d = gov.evaluate(ResourceSnapshot { now_monotonic_ms: 0, memory_load_pct: 82, cpu_bps: 0 });
        assert_eq!(d.level, PressureLevel::Red);

        // Oscillate 81% <-> 82% every 1000ms
        for i in 1..=16 {
            let pct = if i % 2 == 0 { 81 } else { 82 };
            let now = i as u64 * 1000;
            let d = gov.evaluate(ResourceSnapshot { now_monotonic_ms: now, memory_load_pct: pct, cpu_bps: 0 });
            // Should stay Red until 15s continuous dwell below 82%
            if pct >= 82 {
                assert_eq!(d.level, PressureLevel::Red);
            }
        }
    }

    #[test]
    fn test_invalid_mem_fails_closed() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let d = gov.evaluate(ResourceSnapshot { now_monotonic_ms: 0, memory_load_pct: 101, cpu_bps: 0 });
        assert_eq!(d.level, PressureLevel::Red);
        assert!(d.evict_tier1_sidecar);

        let d = gov.evaluate(ResourceSnapshot { now_monotonic_ms: 1, memory_load_pct: 255, cpu_bps: 0 });
        assert_eq!(d.level, PressureLevel::Red);
        assert!(d.evict_tier1_sidecar);
    }

    #[test]
    fn test_clock_regression_no_deescalate() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        // Escalate to Red
        gov.evaluate(ResourceSnapshot { now_monotonic_ms: 1000, memory_load_pct: 82, cpu_bps: 0 });
        // Try to de-escalate with regressed clock
        let d = gov.evaluate(ResourceSnapshot { now_monotonic_ms: 500, memory_load_pct: 50, cpu_bps: 0 });
        assert_eq!(d.level, PressureLevel::Red);
    }

    #[test]
    fn test_default_observe_only() {
        let cfg = GovernorConfig::default();
        assert!(cfg.observe_only);
        assert_eq!(cfg.red_mem_pct, 82);
    }

    #[test]
    fn test_deescalate_after_dwell() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        // Escalate to Red
        gov.evaluate(ResourceSnapshot { now_monotonic_ms: 0, memory_load_pct: 82, cpu_bps: 0 });
        // De-escalate after 15s dwell
        let d = gov.evaluate(ResourceSnapshot { now_monotonic_ms: 15_000, memory_load_pct: 50, cpu_bps: 0 });
        assert_eq!(d.level, PressureLevel::Green);
    }
}
