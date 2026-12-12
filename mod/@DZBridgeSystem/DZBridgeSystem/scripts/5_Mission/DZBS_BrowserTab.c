// "WORLDS" tab of the server browser (PC), next to Favorites, Official,
// Community and LAN. Added at runtime by TabberUI.AddTab: no vanilla layout copied.
// List of clusters (addresses written into the mod + added by the player), "name — address"
// when the name is known (written into the mod or learned during the search), and on its right the
// card of the chosen cluster (name, address, description written into the mod); "Join":
// - already visited this cluster: direct connection to its last map;
// - otherwise: cards of the cluster's maps (DayZ browser filtered on the address), one click connects.
// The server sends the player back to their character's map anyway (residence).

class DZBS_BrowserTab extends ServerBrowserTab
{
	protected Widget m_List;                  // content of the list panel (vanilla rows)
	protected ref array<Widget> m_RowWidgets; // one vanilla row per address
	protected ref TStringArray m_IpRows;      // address of each row
	protected int m_Sel = -1;
	protected ref TStringArray m_HiddenCols; // columns of the vanilla row that the header lacks
	protected ref map<string, string> m_InfoMaps;    // address -> "N maps" (after search)
	protected ref map<string, string> m_InfoPlayers; // address -> "3 / 120"
	protected ref map<string, string> m_InfoPing;    // address -> best ping
	protected int m_Phase;                    // 0: local network / address; 1: favorites (fallback)
	protected ref array<ref GetServersResultRow> m_Pending;
	protected EditBoxWidget m_Input;
	protected Widget m_Add;
	protected Widget m_Cards;
	protected TextWidget m_Status;
	protected TextWidget m_DescName;
	protected TextWidget m_DescIp;
	protected MultilineTextWidget m_DescText;

	protected string m_Ip;            // address whose maps are shown
	protected bool m_Searching;
	protected ref map<Widget, ref GetServersResultRow> m_CardRows;
	protected ref TStringArray m_Seen;

	protected override void Construct(Widget parent, ServerBrowserMenuNew menu, TabType type)
	{
		m_Root = GetGame().GetWorkspace().CreateWidgets("DZBridgeSystem/gui/layouts/dzbs_tab.layout", parent);
		m_Menu = menu;
		m_TabType = type;
		super.Construct(parent, menu, type); // internal tables of the base class
		m_CardRows = new map<Widget, ref GetServersResultRow>;
		m_Seen = new TStringArray;
		m_IpRows = new TStringArray;
		m_RowWidgets = new array<Widget>;
		m_HiddenCols = new TStringArray;
		m_HiddenCols.Insert("favorite_button");
		m_HiddenCols.Insert("expand_button");
		m_HiddenCols.Insert("modded_icon_panel");
		m_HiddenCols.Insert("lock");
		m_HiddenCols.Insert("server_time_panel");
		m_HiddenCols.Insert("server_slots_panel");
		m_HiddenCols.Insert("detailed_info");
		m_InfoMaps = new map<string, string>;
		m_InfoPlayers = new map<string, string>;
		m_InfoPing = new map<string, string>;
		m_Pending = new array<ref GetServersResultRow>;
		m_List = m_Root.FindAnyWidget("dzbs_list_content");
		m_Input = EditBoxWidget.Cast(m_Root.FindAnyWidget("dzbs_ip_input"));
		m_Add = m_Root.FindAnyWidget("dzbs_add");
		m_Cards = m_Root.FindAnyWidget("dzbs_cards");
		m_Status = TextWidget.Cast(m_Root.FindAnyWidget("dzbs_status"));
		m_DescName = TextWidget.Cast(m_Root.FindAnyWidget("dzbs_desc_name"));
		m_DescIp = TextWidget.Cast(m_Root.FindAnyWidget("dzbs_desc_ip"));
		m_DescText = MultilineTextWidget.Cast(m_Root.FindAnyWidget("dzbs_desc_text"));
		m_Root.SetHandler(this);
		FillIps("");
	}

	// ── Browser calls (ServerBrowserTab methods) ──

	override void RefreshList()
	{
		m_Searching = false;
		FillIps(SelectedIp());
		// Maps and name of the chosen cluster, without waiting for "Join".
		if (SelectedIp() != "")
			Search(SelectedIp());
		else
			Status("");
	}

	override void Focus()
	{
	}

	override void OnDLCChange()
	{
	}

	override void OnLoadServerModsAsync(string server_id, array<string> mods)
	{
	}

	override void OnLoadServersAsyncConsole(GetServersResult result_list, EBiosError error, string response)
	{
	}

	override void OnLoadServersAsyncPC(GetServersResult result_list, EBiosError error, string response)
	{
		if (!m_Searching)
			return;
		if (result_list && result_list.m_Results)
		{
			foreach (GetServersResultRow row : result_list.m_Results)
			{
				if (!row || m_Seen.Find(row.m_Id) >= 0)
					continue;
				if (m_Phase == 1)
				{
					// Favorites fallback: sort by cluster name at the end of the search.
					m_Seen.Insert(row.m_Id);
					m_Pending.Insert(row);
					continue;
				}
				// Local network query: only returns LAN servers. Internet query:
				// the exact address only.
				if (!IsLocal(m_Ip) && HostOf(row.m_Id) != m_Ip)
					continue;
				m_Seen.Insert(row.m_Id);
				Accept(row);
			}
		}
		if (response == "thelastone")
		{
			// Servers of the machine/LAN announced under another (public) IP: LAN discovery
			// does not see them, but the player's favorites, queried by IP:port, do.
			if (m_Phase == 0 && IsLocal(m_Ip) && m_CardRows.Count() == 0)
			{
				SearchFavorites();
				return;
			}
			if (m_Phase == 1)
				AcceptPending();
			m_Searching = false;
			FillIps(m_Ip); // name possibly learned
			ShowCount(false);
			if (m_CardRows.Count() == 0)
				ShowDesc(m_Ip);
		}
	}

	// ── "Join" on this tab ──

	void Join()
	{
		string ip = SelectedIp();
		if (ip == "")
		{
			Status(DZBS_L.T("#STR_DZBS_PICK_CLUSTER"));
			return;
		}
		int port = DZBS_Book.LastPort(ip);
		if (port > 0)
		{
			Status(DZBS_L.T("#STR_DZBS_CONNECT_LAST"));
			Connect(ip, ip, port, 0);
			return;
		}
		Search(ip);
	}

	// ── Addresses ──

	protected void Status(string text)
	{
		if (m_Status)
			m_Status.SetText(text);
	}

	// "Loading… Server(s) found: N" (localized vanilla texts), then "Server(s) found: N".
	protected void ShowCount(bool loading)
	{
		string found = string.Format("#servers_found: %1", m_CardRows.Count());
		if (loading)
			Status(string.Format("#dayz_game_loading %1", found));
		else
			Status(found);
	}

	// One row per address, created from the browser's vanilla row layout (same font,
	// same colors, same alternation).
	protected void FillIps(string select)
	{
		if (!m_List)
			return;
		foreach (Widget old : m_RowWidgets)
		{
			if (old)
				old.Unlink();
		}
		m_RowWidgets.Clear();
		m_IpRows.Clear();
		TStringArray ips = DZBS_Book.AllIps();
		foreach (string ip : ips)
		{
			Widget r = GetGame().GetWorkspace().CreateWidgets("gui/layouts/new_ui/server_browser/pc/server_browser_list_entry_pages.layout", m_List);
			if (!r)
				continue;
			r.Enable(true);
			// Header columns: Server / Map / Players / Ping.
			foreach (string hide : m_HiddenCols)
			{
				Widget hw = r.FindAnyWidget(hide);
				if (hw)
					hw.Show(false);
			}
			string label = ip;
			string name = DZBS_Book.Name(ip);
			if (name != "")
				label = name;
			SetRowText(r, "server_name", label);
			string t;
			m_InfoMaps.Find(ip, t);
			SetRowText(r, "server_map", t);
			t = "";
			m_InfoPlayers.Find(ip, t);
			SetRowText(r, "server_population", t);
			t = "";
			m_InfoPing.Find(ip, t);
			SetRowText(r, "server_ping", t);
			r.SetHandler(this);
			m_RowWidgets.Insert(r);
			m_IpRows.Insert(ip);
		}
		int row = ips.Find(select);
		if (row < 0 && ips.Count() > 0)
			row = 0;
		SelectRow(row);
	}

	protected void SetRowText(Widget r, string wname, string text)
	{
		TextWidget tw = TextWidget.Cast(r.FindAnyWidget(wname));
		if (tw)
			tw.SetText(text);
	}

	// Row colors of the vanilla browser: red selection, otherwise alternating black 0.3 / 0.
	protected void PaintRow(int i)
	{
		if (i < 0 || i >= m_RowWidgets.Count())
			return;
		Widget r = m_RowWidgets[i];
		if (i == m_Sel)
		{
			r.SetColor(ARGB(255, 200, 0, 0));
			r.SetAlpha(1);
		}
		else
		{
			r.SetColor(ARGB(255, 0, 0, 0));
			if (i % 2)
				r.SetAlpha(0);
			else
				r.SetAlpha(0.3);
		}
	}

	protected void SelectRow(int row)
	{
		int old = m_Sel;
		m_Sel = row;
		PaintRow(old);
		for (int i = 0; i < m_RowWidgets.Count(); i++)
			PaintRow(i);
		ShowDesc(SelectedIp());
	}

	// Card of the chosen cluster, to the right of the list.
	protected void ShowDesc(string ip)
	{
		string name = "";
		string desc = "";
		if (ip != "")
		{
			name = DZBS_Book.Name(ip);
			desc = DZBS_Book.Description(ip);
			if (name == "")
				name = DZBS_L.T("#STR_DZBS_NO_NAME");
			if (desc == "")
				desc = DZBS_L.T("#STR_DZBS_NO_DESC");
		}
		if (m_DescName)
			m_DescName.SetText(name);
		if (m_DescIp)
			m_DescIp.SetText(ip);
		if (m_DescText)
			m_DescText.SetText(desc);
	}

	protected string SelectedIp()
	{
		if (m_Sel < 0 || m_Sel >= m_IpRows.Count())
			return "";
		return m_IpRows[m_Sel];
	}

	protected void AddTyped()
	{
		string ip = m_Input.GetText();
		ip = ip.Trim(); // Trim returns a copy
		if (!DZBS_Book.AddIp(ip))
		{
			Status(DZBS_L.T("#STR_DZBS_BAD_ADDR"));
			return;
		}
		m_Input.SetText("");
		FillIps(ip);
		Status(DZBS_L.F1("#STR_DZBS_ADDED", ip));
	}

	// ── Maps ──

	protected static bool IsLocal(string ip)
	{
		return ip == "localhost" || ip.IndexOf("127.") == 0 || ip.IndexOf("10.") == 0 || ip.IndexOf("192.168.") == 0;
	}

	protected static string HostOf(string id)
	{
		int c = id.IndexOf(":");
		if (c <= 0)
			return id;
		return id.Substring(0, c);
	}

	protected void ClearCards()
	{
		foreach (Widget card, GetServersResultRow row : m_CardRows)
		{
			if (card)
				card.Unlink();
		}
		m_CardRows.Clear();
		m_Seen.Clear();
	}

	protected void Search(string ip)
	{
		ClearCards();
		m_Pending.Clear();
		m_Ip = ip;
		m_Phase = 0;
		ShowCount(true);
		GetServersInput input = new GetServersInput();
		input.m_RowsPerPage = 100;
		input.m_Platform = 1;
		// Local network: the master server does not know these addresses.
		if (IsLocal(ip))
			input.SetLAN();
		else
			input.SetHostIp(ip);
		m_Searching = true;
		OnlineServices.LoadServers(input);
	}

	// Fallback: the player's favorites, queried by IP:port as in the FAVORITES tab.
	protected void SearchFavorites()
	{
		m_Phase = 1;
		GetServersInput input = new GetServersInput();
		input.m_RowsPerPage = 100;
		input.m_Platform = 1;
		input.SetFavorited(true);
		AddFavoritesToFilter(input);
		OnlineServices.LoadServers(input);
	}

	// Cluster name from a server name "Cluster - Map": the text before the last " - ".
	protected static string ClusterOf(string server_name)
	{
		int c = server_name.LastIndexOf(" - ");
		if (c <= 0)
			return server_name;
		return server_name.Substring(0, c);
	}

	protected void Accept(GetServersResultRow row)
	{
		if (m_CardRows.Count() == 0)
			DZBS_Book.SetName(m_Ip, ClusterOf(row.m_Name)); // cluster name, taken from its servers
		AddCard(row);
		UpdateInfo();
		ShowCount(true);
	}

	// Favorites: keeps the cluster's servers (known name, otherwise the most common prefix).
	protected void AcceptPending()
	{
		string want = ClusterOf(DZBS_Book.Name(m_Ip)); // a name learned by a previous version may contain " - Map"
		if (want == "")
		{
			int best = 0;
			foreach (GetServersResultRow a : m_Pending)
			{
				string pre = ClusterOf(a.m_Name);
				int n = 0;
				foreach (GetServersResultRow b : m_Pending)
				{
					if (ClusterOf(b.m_Name) == pre)
						n++;
				}
				if (n > best)
				{
					best = n;
					want = pre;
				}
			}
		}
		foreach (GetServersResultRow row : m_Pending)
		{
			if (want != "" && row.m_Name.IndexOf(want) == 0)
				Accept(row);
		}
		m_Pending.Clear();
	}

	// Summary of the chosen cluster in its row: number of maps, players, best ping.
	protected void UpdateInfo()
	{
		int players = 0;
		int slots = 0;
		int ping = 0;
		foreach (Widget card, GetServersResultRow row : m_CardRows)
		{
			players += row.m_CurrentNumberPlayers;
			slots += row.m_MaxPlayers;
			if (row.m_Ping > 0 && (ping == 0 || row.m_Ping < ping))
				ping = row.m_Ping;
		}
		m_InfoMaps.Set(m_Ip, m_CardRows.Count().ToString() + " cartes");
		m_InfoPlayers.Set(m_Ip, players.ToString() + " / " + slots.ToString());
		if (ping > 0)
			m_InfoPing.Set(m_Ip, ping.ToString());
		else
			m_InfoPing.Set(m_Ip, "");
	}

	protected void AddCard(GetServersResultRow row)
	{
		if (m_CardRows.Count() >= 8)
			return; // 4 × 2 maps
		Widget card = GetGame().GetWorkspace().CreateWidgets("DZBridgeSystem/gui/layouts/dzbs_card.layout", m_Cards);
		if (!card)
			return;
		DZBS_Maps.SetCover(card, "dzbs_card_image", row.m_MapNameToRun);
		TextWidget title = TextWidget.Cast(card.FindAnyWidget("dzbs_card_title"));
		TextWidget players = TextWidget.Cast(card.FindAnyWidget("dzbs_card_players"));
		if (title)
			title.SetText(DZBS_Maps.Title(row.m_MapNameToRun));
		if (players)
			players.SetText(string.Format(DZBS_L.T("#STR_DZBS_PLAYERS_FMT"), row.m_CurrentNumberPlayers, row.m_MaxPlayers));
		card.SetHandler(this);
		m_CardRows.Insert(card, row);
	}

	// `key`: chosen cluster (remembered); `host`: address to join.
	protected void Connect(string key, string host, int port, int query_port)
	{
		DZBS_Book.SetLast(key, port);
		if (query_port > 0)
			GetDayZGame().ConnectFromServerBrowserEx(host, port, query_port);
		else
			GetDayZGame().ConnectFromServerBrowser(host, port);
	}

	// ── Events ──

	override bool OnClick(Widget w, int x, int y, int button)
	{
		if (button != MouseState.LEFT)
			return false;
		if (w == m_Add)
		{
			AddTyped();
			return true;
		}
		int idx = m_RowWidgets.Find(w);
		if (idx >= 0)
		{
			if (idx != m_Sel)
			{
				SelectRow(idx);
				Search(SelectedIp()); // maps and name of the chosen cluster
			}
			return true;
		}
		GetServersResultRow row;
		if (m_CardRows.Find(w, row) && row)
		{
			Status(DZBS_L.F1("#STR_DZBS_CONNECT_MAP", DZBS_Maps.Title(row.m_MapNameToRun)));
			Connect(m_Ip, HostOf(row.m_Id), row.m_HostPort, row.m_SteamQueryPort);
			return true;
		}
		return false;
	}

	override bool OnDoubleClick(Widget w, int x, int y, int button)
	{
		if (m_RowWidgets.Find(w) >= 0)
		{
			Join();
			return true;
		}
		return false;
	}

	// Hovering a row: like the vanilla browser (black background, red name).
	override bool OnMouseEnter(Widget w, int x, int y)
	{
		int idx = m_RowWidgets.Find(w);
		if (idx < 0 || idx == m_Sel)
			return false;
		w.SetColor(ARGB(255, 0, 0, 0));
		w.SetAlpha(1);
		TextWidget n = TextWidget.Cast(w.FindAnyWidget("server_name"));
		if (n)
			n.SetColor(ARGB(255, 255, 0, 0));
		return true;
	}

	override bool OnMouseLeave(Widget w, Widget enterW, int x, int y)
	{
		int idx = m_RowWidgets.Find(w);
		if (idx < 0)
			return false;
		PaintRow(idx);
		TextWidget n = TextWidget.Cast(w.FindAnyWidget("server_name"));
		if (n)
			n.SetColor(ARGB(255, 255, 255, 255));
		return true;
	}
}

modded class ServerBrowserMenuNew
{
	protected ref DZBS_BrowserTab m_DZBS_Tab;
	protected int m_DZBS_Index = -1;

	override Widget Init()
	{
		Widget root = super.Init();
		#ifndef PLATFORM_CONSOLE
		if (m_Tabber)
		{
			m_DZBS_Index = m_Tabber.AddTab(DZBS_L.T("#STR_DZBS_TAB"));
			Widget panel = m_Tabber.GetTab(m_DZBS_Index);
			if (panel)
				m_DZBS_Tab = new DZBS_BrowserTab(panel, this, TabType.NONE);
		}
		#endif
		return root;
	}

	protected bool DZBS_Selected()
	{
		return m_DZBS_Tab && m_Tabber && m_Tabber.GetSelectedIndex() == m_DZBS_Index;
	}

	// Only one highlighted tab: after each change, all tabs are reset to the
	// "off" state except the chosen one (the added tab stayed red at the same time as the vanilla one).
	override void OnTabSwitch()
	{
		if (m_Tabber)
		{
			int sel = m_Tabber.GetSelectedIndex();
			for (int i = 0; i < m_Tabber.GetTabCount(); i++)
			{
				if (i == sel)
					m_Tabber.SelectTabControl(i);
				else
					m_Tabber.DeselectTabControl(i);
			}
		}
		super.OnTabSwitch();
	}

	override ServerBrowserTab GetSelectedTab()
	{
		if (DZBS_Selected())
			return m_DZBS_Tab;
		return super.GetSelectedTab();
	}

	override void Play(bool warnAboutMissingDLC = true)
	{
		if (DZBS_Selected())
		{
			m_DZBS_Tab.Join();
			return;
		}
		super.Play(warnAboutMissingDLC);
	}
}
