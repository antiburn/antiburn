export type PromotionCampaign = "claude_mod" | "antiburn_cloud"

export type PromotionAction =
  | { type: "screen"; label: string; target: "announcement" | "setup" }
  | { type: "external"; label: string; url: string }
  | { type: "app"; label: string; target: "settings"; pane: "usage" }

type PromotionMediaSource = {
  kind: "image"
  src: string
  poster?: string
  loop?: { src: string; after_ms: number }
}

export type PromotionMedia = PromotionMediaSource & {
  alt: string
  light?: PromotionMediaSource
}

export type PromotionFeature = {
  icon: "gauge" | "clock" | "file-search" | "folder-check" | "cloud-check"
  title: string
  description: string
}

export type PromotionStep = {
  title: string
  command?: string
  description?: string
}

type PromotionAnnouncement = {
  eyebrow?: string
  title: string
  description: string
  media?: PromotionMedia
  features?: PromotionFeature[]
  primary_action?: PromotionAction
  secondary_action?: PromotionAction
}

export type PromotionSetup = {
  title: string
  description: string
  steps: PromotionStep[]
  secondary_action?: PromotionAction
}

export type PromotionSidebar = {
  title: string
  description: string
  link_label?: string
  badge?: string
  icon: string
  priority: number
  audience: { type: "all" } | { type: "detected_agents"; agents: string[] }
}

export type PromotionDefinition = {
  schema_version: 1
  id: string
  revision: number
  title: string
  development_only?: boolean
  local_only?: boolean
  analytics?: { campaign: PromotionCampaign }
  sidebar?: PromotionSidebar
  screens: {
    announcement: PromotionAnnouncement
    setup?: PromotionSetup
  }
}
