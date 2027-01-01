use super::{
    ComponentsReport, EnginePlan, FxHashSet, Language, MissingTool, MissingToolMap, PlanMap, ResolvedComponents,
    RunPlan, Withdrawal, WithdrawnMap,
};

impl RunPlan {
    /// A plan serving one config and language pair with the supplied test engines.
    pub(in crate::runner) fn serving(config_id: usize, language: Language, engines: Vec<EnginePlan>) -> Self {
        let mut plans = PlanMap::default();
        plans.insert((config_id, language), engines);
        Self {
            plans,
            withdrawn: WithdrawnMap::default(),
            selected_only: false,
            missing_tools: MissingToolMap::default(),
            fs_withdrawn: FxHashSet::default(),
            components: ComponentsReport::default(),
            resolved: ResolvedComponents::default(),
        }
    }

    /// Record the reason that narrowed the pair's plan.
    pub(in crate::runner) fn withdrawn(mut self, config_id: usize, language: Language, withdrawal: Withdrawal) -> Self {
        self.selected_only |= matches!(withdrawal, Withdrawal::Only);
        self.withdrawn.insert((config_id, language), withdrawal);
        self
    }

    /// Record a native tool that is wanted for the pair and absent from the host.
    pub(in crate::runner) fn missing_tool(mut self, config_id: usize, language: Language, tool: &'static str) -> Self {
        self.missing_tools
            .entry((config_id, language))
            .or_default()
            .push(MissingTool {
                engine_name: tool,
                tool_name: tool,
            });
        self
    }
}
