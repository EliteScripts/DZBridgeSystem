// "Sleep" action: offered near a gate's bed (list sent by the server), without aiming at an object.
// The whole decision is server-side (DZBS_Server).
class DZBS_ActionTravel : ActionInteractBase
{
	protected string m_DZBS_Text = "#STR_DZBS_SLEEP";

	void DZBS_ActionTravel()
	{
		m_CommandUID = DayZPlayerConstants.CMD_ACTIONMOD_INTERACTONCE;
		m_StanceMask = DayZPlayerConstants.STANCEMASK_ERECT | DayZPlayerConstants.STANCEMASK_CROUCH;
		m_FullBody = false;
	}

	override void CreateConditionComponents()
	{
		m_ConditionItem = new CCINone;
		m_ConditionTarget = new CCTNone;
	}

	override string GetText() { return DZBS_L.Msg(m_DZBS_Text); }  // "#STR_KEY|arg" translated client-side
	override bool HasTarget() { return false; }
	override bool HasProgress() { return false; }

	override bool ActionCondition(PlayerBase player, ActionTarget target, ItemBase item)
	{
		if (!player || !player.IsAlive() || player.IsInVehicle() || player.IsRestrained())
			return false;
		if (GetGame().IsDedicatedServer())
			return true; // the server rechecks everything at execution
		string text = DZBS_ClientGates.Near(player.GetPosition());
		if (text == "")
			return false;
		m_DZBS_Text = text;
		return true;
	}

	override void OnExecuteServer(ActionData action_data)
	{
		PlayerBase player = PlayerBase.Cast(action_data.m_Player);
		if (player)
			DZBS_Server.RequestTravel(player);
	}
}

// Every action must be declared here, otherwise AddAction ignores it.
modded class ActionConstructor
{
	override void RegisterActions(TTypenameArray actions)
	{
		super.RegisterActions(actions);
		actions.Insert(DZBS_ActionTravel);
		actions.Insert(DZBS_ActionLaunchMissile);
	}
}
