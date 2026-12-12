// HUD marker to the right of the stamina bar: icon of the map the player is on,
// permanently; during the departure countdown, the icon makes way for the seconds,
// then, once the count has elapsed (waiting for the relay), for a door. Right next to it: travel
// status icon (refusal, cancellation, waiting) for a few seconds; no chat message.
class DZBS_WorldHud
{
	protected static Widget s_Root;
	protected static ImageWidget s_Icon;
	protected static TextWidget s_Text;
	protected static ImageWidget s_Door;
	protected static ImageWidget s_Status;
	protected static int s_StatusUntil; // GetTime() when the status icon display ends
	protected static bool s_HasIcon;
	protected static int s_End;     // GetTime() when the count ends (ms)
	protected static bool s_On;     // countdown in progress
	protected static bool s_Hidden; // player asleep: nothing displayed

	protected static const int GAP = 8;
	protected static const int STATUS_MS = 4000;

	static string Icon(string world)
	{
		string w = world;
		w.ToLower();
		if (w == "chernarusplus" || w == "enoch" || w == "sakhal" || w == "nasdara")
			return "DZBridgeSystem\\data\\icons\\" + w + ".edds";
		return "";
	}

	// Server order: countdown before departure (the destination map is no longer displayed).
	static void Start(int ms)
	{
		s_End = GetGame().GetTime() + ms;
		s_On = true;
	}

	static void Stop()
	{
		s_On = false;
	}

	static void SetHidden(bool hidden)
	{
		s_Hidden = hidden;
	}

	// Server order: travel status (DZBS_Status), shown STATUS_MS.
	static void Flash(int code)
	{
		if (!s_Root)
		{
			if (!Create())
				return;
		}
		string tex = DZBS_Status.Icon(code);
		if (!s_Status || tex == "")
			return;
		if (!s_Status.LoadImageFile(0, tex))
			return;
		s_Status.SetImage(0);
		s_StatusUntil = GetGame().GetTime() + STATUS_MS;
	}

	// End of mission: widgets destroyed, recreated on the next one.
	static void Destroy()
	{
		s_On = false;
		if (s_Root)
			s_Root.Unlink();
		s_Root = null;
		s_Icon = null;
		s_Text = null;
		s_Door = null;
		s_Status = null;
		s_StatusUntil = 0;
		s_HasIcon = false;
	}

	protected static bool Create()
	{
		s_Root = GetGame().GetWorkspace().CreateWidgets("DZBridgeSystem/gui/layouts/dzbs_worldhud.layout");
		if (!s_Root)
			return false;
		s_Icon = ImageWidget.Cast(s_Root.FindAnyWidget("dzbs_hud_icon"));
		s_Text = TextWidget.Cast(s_Root.FindAnyWidget("dzbs_hud_text"));
		string tex = Icon(GetGame().GetWorldName());
		s_HasIcon = false;
		if (s_Icon && tex != "")
			s_HasIcon = s_Icon.LoadImageFile(0, tex);
		if (s_HasIcon)
			s_Icon.SetImage(0);
		s_Status = ImageWidget.Cast(s_Root.FindAnyWidget("dzbs_hud_status"));
		s_Door = ImageWidget.Cast(s_Root.FindAnyWidget("dzbs_hud_door"));
		bool doorOk = false;
		if (s_Door)
			doorOk = s_Door.LoadImageFile(0, "DZBridgeSystem\\data\\icons\\door.edds");
		if (doorOk)
			s_Door.SetImage(0);
		else
			s_Door = null; // without an image: the countdown stays on "1"
		s_Root.Show(false);
		return true;
	}

	// Every frame, from MissionGameplay.
	static void Update(Widget hudRoot)
	{
		if (!s_Root)
		{
			if (!Create())
				return;
		}
		if (s_Hidden)
		{
			s_Root.Show(false);
			return;
		}
		Widget panel;
		bool hud = false;
		if (hudRoot)
			panel = hudRoot.FindAnyWidget("PlayerPanel"); // vanilla stamina bar
		if (panel)
			hud = panel.IsVisibleHierarchy();

		// Count elapsed: the departure waits for the relay, the door replaces the seconds.
		int left = s_End - GetGame().GetTime();
		bool atDoor = s_On && left <= 0 && s_Door != null;
		bool showStatus = s_Status != null && GetGame().GetTime() < s_StatusUntil;
		if (s_Status)
			s_Status.Show(showStatus);
		if (s_Icon)
			s_Icon.Show(!s_On && s_HasIcon);
		if (s_Door)
			s_Door.Show(atDoor);
		if (s_Text)
		{
			s_Text.Show(s_On && !atDoor);
			if (s_On && !atDoor)
			{
				int secs = 1;
				if (left > 0)
					secs = (left + 999) / 1000;
				s_Text.SetText(secs.ToString());
			}
		}

		float rw, rh;
		s_Root.GetScreenSize(rw, rh);
		if (hud)
		{
			float x, y, w, h;
			panel.GetScreenPos(x, y);
			panel.GetScreenSize(w, h);
			s_Root.SetScreenPos(x + w + GAP, y + (h - rh) / 2);
			s_Root.Show(s_On || s_HasIcon || showStatus);
			return;
		}
		// HUD hidden: the map icon disappears with it; countdown and status stay at the bottom right.
		if (s_Icon)
			s_Icon.Show(false);
		if (s_On || showStatus)
		{
			int sw, sh;
			GetScreenSize(sw, sh);
			s_Root.SetScreenPos(sw - rw - 260, sh - rh - 60);
		}
		s_Root.Show(s_On || showStatus);
	}
}
