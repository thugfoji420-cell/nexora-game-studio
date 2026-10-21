import { invoke } from "@tauri-apps/api/core";

// Frontend wrapper for the Rust `web_research` command: search the web and
// read the top pages (DuckDuckGo + plain fetches, no API key). The chat does
// this automatically before research-shaped replies when online.

export interface SearchResult {
  title: string;
  url: string;
  snippet: string;
}

export interface SourceExcerpt {
  title: string;
  url: string;
  excerpt: string;
}

export interface ResearchReport {
  query: string;
  results: SearchResult[];
  sources: SourceExcerpt[];
}

/** Run one web research pass (search + read top sources). */
export const webResearch = (query: string, maxSources?: number): Promise<ResearchReport> =>
  invoke<ResearchReport>("web_research", { query, maxSources });
