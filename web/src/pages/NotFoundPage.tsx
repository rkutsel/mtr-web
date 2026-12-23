import { Link } from "react-router";
import { EmptyState } from "../components/ui/States";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

export function NotFoundPage() {
  useDocumentTitle("Not found");
  return (
    <EmptyState
      icon="alert"
      title="Page not found"
      action={
        <Link to="/" className="text-sm font-medium text-accent hover:underline">
          Back to overview
        </Link>
      }
    >
      The page you are looking for does not exist.
    </EmptyState>
  );
}
