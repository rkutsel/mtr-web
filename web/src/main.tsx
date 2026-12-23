import { QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router";
import { App } from "./app/App";
import { createQueryClient } from "./app/queryClient";
import { setUnauthorizedHandler } from "./api/client";
import { keys } from "./api/hooks";
import { applyTheme, readStoredTheme } from "./lib/theme";
import "./index.css";

applyTheme(readStoredTheme());

const queryClient = createQueryClient();
// Any 401 re-probes the session; the auth gate then redirects to /login.
setUnauthorizedHandler(() => {
  void queryClient.invalidateQueries({ queryKey: keys.me });
});

const container = document.getElementById("root");
if (!container) throw new Error("#root element is missing from index.html");

createRoot(container).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <BrowserRouter>
        <App />
      </BrowserRouter>
    </QueryClientProvider>
  </StrictMode>,
);
