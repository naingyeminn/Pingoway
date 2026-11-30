import { useEffect, useState, type ComponentProps } from "react";
import SwaggerUI from "swagger-ui-react";
import "swagger-ui-react/swagger-ui.css";
import yaml from "js-yaml";

import { api } from "./api";

type Props = {
  product: string;
  /** Required for the publisher view; ignored for the developer view. */
  namespace?: string;
  developer?: boolean;
};

function parseSpec(raw: string): Record<string, unknown> {
  const parsed = raw.trimStart().startsWith("{")
    ? JSON.parse(raw)
    : yaml.load(raw);
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("the document is not an OpenAPI object");
  }
  return parsed as Record<string, unknown>;
}

export default function ApiDocs({ product, namespace, developer }: Props) {
  const [spec, setSpec] = useState<Record<string, unknown> | null>(null);
  const [error, setError] = useState("");

  // Swagger UI ships a complete dark theme behind `html.dark-mode`. Scope it to
  // the lifetime of the viewer so the rest of the portal is unaffected.
  useEffect(() => {
    document.documentElement.classList.add("dark-mode");
    return () => document.documentElement.classList.remove("dark-mode");
  }, []);

  useEffect(() => {
    let cancelled = false;
    setSpec(null);
    setError("");

    const load =
      developer || !namespace
        ? api.meProductOpenApi(product)
        : api.productOpenApi(namespace, product);

    load
      .then((raw) => {
        if (cancelled) return;
        setSpec(parseSpec(raw));
      })
      .catch((err) => {
        if (cancelled) return;
        setError(err instanceof Error ? err.message : "could not load the spec");
      });

    return () => {
      cancelled = true;
    };
  }, [product, namespace, developer]);

  if (error) {
    return (
      <div className="notice error">
        Could not load the API reference: {error}
      </div>
    );
  }

  if (!spec) {
    return <p className="muted">Loading API reference…</p>;
  }

  // `validatorUrl` is supported at runtime but missing from the published
  // type definitions, so the whole option bag is cast.
  const options = {
    spec,
    layout: "BaseLayout",
    docExpansion: "list",
    defaultModelsExpandDepth: -1,
    supportedSubmitMethods: [],
    tryItOutEnabled: false,
    validatorUrl: null,
    deepLinking: true,
    filter: true,
    displayOperationId: false,
    persistAuthorization: false,
    syntaxHighlight: { activated: true, theme: "agate" },
  } as unknown as ComponentProps<typeof SwaggerUI>;

  return (
    <div className="api-docs">
      <SwaggerUI {...options} />
    </div>
  );
}
