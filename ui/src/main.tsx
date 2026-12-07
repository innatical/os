import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import {
  QueryClient,
  QueryClientProvider,
  useQuery,
} from "@tanstack/react-query";
import { Dashboard } from "@/components/dashboard";
import { Problem } from "@/components/problem";
import { Member, Setup } from "@/components/setup";
import { SignIn } from "@/components/sign-in";
import { api } from "@/lib/api";
import { errorText } from "@/lib/errors";
import "./globals.css";

const queryClient = new QueryClient();

const App = () => {
  const { data, error } = useQuery({ queryKey: ["status"], queryFn: api.status });
  if (data?.user) return (
    <Dashboard user={data.user} cloud={data.cloud} cloudUrl={data.cloud_url} />
  );
  if (data?.mode === "setup" && data.cluster) {
    return <Member name={data.cluster.name} home={data.cluster.home} />;
  }
  if (data?.mode === "setup") return <Setup />;
  if (data) return <SignIn setup={data.setup_required} />;
  return (
    <div className="mx-auto max-w-md p-6">
      <Problem>{error ? errorText(error) : null}</Problem>
    </div>
  );
};

createRoot(document.getElementById("app")!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <App />
    </QueryClientProvider>
  </StrictMode>,
);
