import type { TDataAccessService } from "../data-access-service/data-access-service.types.js";
import type { TSearchContentInput, TSearchContentResult } from "@hw/harwex-notes-protocol";

// Turns the decoded text of a file into the text that search looks at. Returning null
// means the file matches on its name alone (SRCH-7).
type TSearchStrategy = (text: string) => string | null;

type TSearchService = {
  searchContent: (input: TSearchContentInput) => Promise<TSearchContentResult>;
};

type TSearchServiceDeps = {
  dataAccessService: TDataAccessService;
};

export type {
  TSearchStrategy,
  TSearchService,
  TSearchServiceDeps,
};
