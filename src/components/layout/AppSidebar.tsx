import { useCallback, useState } from "react";
import { Link, useLocation } from "react-router-dom";
import { ExternalLink, LayoutDashboard, Network } from "lucide-react";
import { FolderIcon, ChatIcon, PlugIn } from "@/icons";
import BlockLogo from "@/components/shared/BlockLogo";
import { openGraphViewer } from "@/utils/apicalls";

type NavItem = {
  name: string;
  icon: React.ReactNode;
  path?: string;
  subItems?: { name: string; path: string }[];
};

const navItems: NavItem[] = [
  {
    icon: <LayoutDashboard className="w-6 h-6" />,
    name: "Dashboard",
    path: "/dashboard",
  },
  {
    icon: <FolderIcon />,
    name: "Embed",
    subItems: [
      { name: "Upload Files", path: "/embed/upload" },
      { name: "Data Management", path: "/embed/data" },
    ],
  },
  {
    icon: <ChatIcon />,
    name: "Query",
    subItems: [{ name: "Fetch Context", path: "/query/fetch" }],
  },
  {
    icon: <PlugIn />,
    name: "MCP",
    subItems: [
      { name: "Create", path: "/mcp/create" },
      { name: "Manage", path: "/mcp/manage" },
      { name: "Connect", path: "/mcp/connect" },
    ],
  },
];

const AppSidebar: React.FC = () => {
  const location = useLocation();
  const [graphError, setGraphError] = useState<string | null>(null);
  const isActive = useCallback(
    (path: string) => {
      return location.pathname === path;
    },
    [location.pathname],
  );

  const handleOpenGraph = async () => {
    setGraphError(null);
    try {
      await openGraphViewer();
    } catch (err) {
      setGraphError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <aside className="w-[225px] shrink-0 flex flex-col bg-sidebar px-4 text-sidebar-foreground border-r border-sidebar-border shadow-lg">
      <div className="py-4 flex justify-center">
        <Link to="/" className="logo-container w-full flex items-center justify-center px-3 py-5 rounded-xl">
          <BlockLogo className="sidebar-block-logo max-w-[190px]" />
        </Link>
      </div>
      <div className="flex flex-col overflow-y-auto no-scrollbar mt-2.5">
        <nav className="mb-6">
          <ul className="flex flex-col gap-4">
            {navItems.map((nav) => (
              <li key={nav.name}>
                {!nav.subItems && nav.path === "/dashboard" ? (
                  <>
                    <Link
                      to={nav.path}
                      className={`menu-item-dashboard group ${isActive(nav.path) ? "menu-item-dashboard-active" : "menu-item-dashboard-inactive"}`}
                    >
                      <span className={`menu-item-icon-size ${isActive(nav.path) ? "menu-item-icon-active" : "menu-item-icon-inactive"}`}>{nav.icon}</span>
                      <span className="menu-item-text font-semibold">{nav.name}</span>
                    </Link>
                    <div className="mx-3 mt-4 border-b border-sidebar-border" />
                  </>
                ) : nav.subItems ? (
                  <div className="menu-item group menu-item-active cursor-pointer">
                    <span className="menu-item-icon-size menu-item-icon-active">{nav.icon}</span>
                    <span className="menu-item-text">{nav.name}</span>
                  </div>
                ) : (
                  nav.path && (
                    <Link to={nav.path} className={`menu-item group ${isActive(nav.path) ? "menu-item-active" : "menu-item-inactive"}`}>
                      <span className={`menu-item-icon-size ${isActive(nav.path) ? "menu-item-icon-active" : "menu-item-icon-inactive"}`}>{nav.icon}</span>
                      <span className="menu-item-text">{nav.name}</span>
                    </Link>
                  )
                )}
                {nav.subItems && (
                  <ul className="mt-2 space-y-1 ml-8">
                    {nav.subItems.map((sub) => (
                      <li key={sub.name}>
                        <Link
                          to={sub.path}
                          className={`menu-dropdown-item ${isActive(sub.path) ? "menu-dropdown-item-active" : "menu-dropdown-item-inactive"}`}
                        >
                          {sub.name}
                        </Link>
                      </li>
                    ))}
                  </ul>
                )}
              </li>
            ))}
            <li>
              <div className="mx-3 mb-3 border-b border-sidebar-border" />
              <button
                type="button"
                onClick={handleOpenGraph}
                className="menu-item group menu-item-inactive w-full text-left cursor-pointer"
                title="Open native GPU Code Graph viewer"
              >
                <span className="menu-item-icon-size menu-item-icon-inactive">
                  <Network className="w-5 h-5" />
                </span>
                <span className="menu-item-text flex-1">Code Graph</span>
                <ExternalLink className="w-3.5 h-3.5 opacity-60 group-hover:opacity-100" />
              </button>
              {graphError && (
                <p className="mt-1 px-3 text-xs text-destructive break-words">
                  {graphError}
                </p>
              )}
            </li>
          </ul>
        </nav>
      </div>
    </aside>
  );
};

export default AppSidebar;
