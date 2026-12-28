import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// Pi puts a tool's promptGuidelines in the <rules> section of its own prompt, so replacing
// that prompt with an agent's drops them. For a tool an extension adds, they can hold usage
// the tool's description leaves out, so they go back under the same section name. Pi's own
// tools say in their descriptions what a call needs.
export default function toolRulesExtension(pi: ExtensionAPI): void {
  pi.on("before_agent_start", (event) => {
    const { selectedTools, hiddenTools, sections } = event.systemPromptOptions;
    // A hidden tool's rules are already in the codemode section that lists it.
    const declared = new Set(selectedTools.filter((name) => !hiddenTools.includes(name)));
    const rules = pi
      .getAllTools()
      .filter((tool) => declared.has(tool.name) && tool.sourceInfo.source !== "builtin")
      .flatMap((tool) => tool.promptGuidelines ?? [])
      .map((rule) => rule.trim())
      .filter(Boolean);
    if (rules.length > 0) {
      const formatted = [...new Set(rules)].map((rule) => `- ${rule}`).join("\n");
      sections.rules = sections.rules ? `${sections.rules}\n${formatted}` : formatted;
    }
  });
}
